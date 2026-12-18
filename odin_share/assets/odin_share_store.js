/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

// client side backend for the server side SharedStore of the odin_share ShareService. This registers itself as the
// main.js share backend, i.e. modules should not use this directly but the main.js query API (queryShared(),
// watchShared(), putSharedItem() etc.), which also covers client-local items.
//
// Requests are sent through the websocket and resolved when the response with the same request id comes back.
// Requests issued before the service is connected (i.e. before we got the service's initial 'initExtRoles' message)
// are queued. Watches are re-established after reconnects (watchers get a {op: "reset", items} change).

import * as main from "../odin_server/main.js";
import * as ws from "../odin_server/ws.js";

const MOD_PATH = "odin_share::share_service::ShareService";
const REQUEST_TIMEOUT = 15000; // millis

var isConnected = false;
var queued = []; // [ [msgType, payload] ] sent once we are connected
var pending = new Map(); // request id -> { resolve, reject, timer }
var watches = new Map(); // watch id -> { query, onChange }
var requestCount = 0;
var roleMsgHandler = null; // for role messages (requestRole, publishMsg etc.)

ws.addWsHandler( MOD_PATH, handleWsMessage);

main.setShareBackend({
    query: (query) => request( "queryShared", { query }).then( r => r.items),
    children: (prefix) => request( "childrenShared", { prefix }).then( r => r.nodes),
    watch: watch,
    unwatch: unwatch,
    put: (item, overwrite) => request( "setShared", Object.assign( { overwrite }, item)).then( r => ({ ok: r.ok, error: r.error })),
    remove: (key) => request( "removeShared", { key }).then( r => ({ ok: r.ok, removed: r.removed, error: r.error })),
});

/// set the handler for all non item messages of the share service (roles and published messages)
export function setRoleMsgHandler (handler) { roleMsgHandler = handler; }

/// send a (role) message to the share service. Messages are queued until the service is connected
export function sendShareMessage (msgType, payload) { send( msgType, payload); }

function send (msgType, payload) {
    if (isConnected && ws.isConnected()) {
        ws.sendWsMessage( MOD_PATH, msgType, payload);
    } else {
        queued.push( [msgType, payload]);
    }
}

function request (msgType, payload) {
    let id = "r" + (++requestCount);
    return new Promise( (resolve, reject) => {
        let timer = setTimeout( () => {
            pending.delete(id);
            reject( new Error(`share request ${msgType} timed out`));
        }, REQUEST_TIMEOUT);
        pending.set( id, { resolve, reject, timer });
        send( msgType, Object.assign( { id }, payload));
    });
}

async function watch (query, onChange) {
    let id = "w" + (++requestCount);
    watches.set( id, { query, onChange });
    try {
        let res = await requestWithId( id, "watchShared", { query });
        return { id, items: res.items };
    } catch (e) {
        watches.delete(id);
        throw e;
    }
}

// watch requests use the watch id as request id (the initial result comes back as queryResult with that id)
function requestWithId (id, msgType, payload) {
    return new Promise( (resolve, reject) => {
        let timer = setTimeout( () => {
            pending.delete(id);
            reject( new Error(`share request ${msgType} timed out`));
        }, REQUEST_TIMEOUT);
        pending.set( id, { resolve, reject, timer });
        send( msgType, Object.assign( { id }, payload));
    });
}

function unwatch (id) {
    if (watches.delete(id)) send( "unwatchShared", { id });
}

function resolveRequest (id, result) {
    let p = pending.get(id);
    if (p) {
        clearTimeout( p.timer);
        pending.delete(id);
        p.resolve( result);
        return true;
    }
    return false;
}

function rejectRequest (id, error) {
    let p = pending.get(id);
    if (p) {
        clearTimeout( p.timer);
        pending.delete(id);
        p.reject( new Error(error));
    }
}

function handleWsMessage (msgType, msg) {
    switch (msgType) {
        case "queryResult":
            if (!resolveRequest( msg.id, msg)) handleRewatchResult( msg); // unsolicited: re-established watch after reconnect
            break;
        case "childrenResult":
        case "setResult":
        case "removeResult":
            resolveRequest( msg.id, msg);
            break;
        case "requestFailed":
            rejectRequest( msg.id, msg.error);
            break;
        case "sharedChanged":
            handleSharedChanged( msg);
            break;
        case "watchReset":
            for (let id of msg.ids) rewatch( id);
            break;
        case "initExtRoles":
            handleConnected();
            if (roleMsgHandler) roleMsgHandler( msgType, msg);
            break;
        default:
            if (roleMsgHandler) roleMsgHandler( msgType, msg);
    }
}

function handleSharedChanged (msg) {
    let change = { op: msg.op, key: msg.key, type: msg.type, item: msg.item };
    for (let id of msg.ids) {
        let w = watches.get(id);
        if (w) {
            try { w.onChange( change); } catch (e) { console.error("share watch callback failed: ", e); }
        }
    }
}

// we got the initial message of the share service for a new (or re-established) connection
function handleConnected () {
    let isReconnect = isConnected || watches.size > 0;
    isConnected = true;

    if (isReconnect) { // server side watches are gone - re-establish them
        for (let id of watches.keys()) {
            if (!pending.has(id)) rewatch(id);
        }
    }

    let msgs = queued;
    queued = [];
    for (let [msgType, payload] of msgs) ws.sendWsMessage( MOD_PATH, msgType, payload);
}

function rewatch (id) {
    let w = watches.get(id);
    if (w) send( "watchShared", { id, query: w.query }); // result is handled by handleRewatchResult
}

function handleRewatchResult (msg) {
    let w = watches.get( msg.id);
    if (w) {
        try { w.onChange( { op: "reset", items: msg.items }); } catch (e) { console.error("share watch callback failed: ", e); }
    }
}
