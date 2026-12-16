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

//! support for services with per-connection (on-demand) data subscriptions. Such services keep their subscription
//! state in their data actor (not in the stateless `SpaService`), which needs to know for each subscription key (e.g. a
//! camera or radar station id) which connections subscribed it, and for each connection which keys it subscribed (to
//! clean up when the connection is removed). Since receiver sets of different keys overlap, client messages are sent
//! as a [`WsBatch`] of (receivers, message) pairs through a single [`SendWsMsgBatch`] message to the `SpaServer`
//! (see [`server_send_action`])

use std::{collections::{HashMap, HashSet}, hash::Hash, net::SocketAddr};
use odin_actor::prelude::*;

use crate::spa::{SpaServerMsg, SendWsMsgBatch};

/// (receivers, ws message) pairs that are sent as one [`SendWsMsgBatch`] message to the `SpaServer`
pub type WsBatch = Vec<(Vec<SocketAddr>,String)>;

/// the default send action for actors with per-connection data distribution, which sends the batch as a
/// [`SendWsMsgBatch`] to the `SpaServer`
pub fn server_send_action (hserver: ActorHandle<SpaServerMsg>)->impl DataAction<WsBatch> {
    data_action!( let hserver: ActorHandle<SpaServerMsg> = hserver => |batch: WsBatch| {
        Ok( hserver.try_send_msg( SendWsMsgBatch{ batch })? )
    })
}

/// the bidirectional key <-> connection map of per-connection subscriptions. Keys without subscribers and connections
/// without subscriptions are removed, i.e. [`Subscriptions::keys`] are the keys that currently have subscribers
#[derive(Debug)]
pub struct Subscriptions<K> where K: Eq + Hash + Clone {
    subscribers: HashMap<K,HashSet<SocketAddr>>, // key -> subscribed connections
    conn_subs: HashMap<SocketAddr,HashSet<K>>,   // connection -> subscribed keys
}

impl<K> Default for Subscriptions<K> where K: Eq + Hash + Clone {
    fn default()->Self { Subscriptions { subscribers: HashMap::new(), conn_subs: HashMap::new() } }
}

impl<K> Subscriptions<K> where K: Eq + Hash + Clone {
    pub fn new ()->Self { Self::default() }

    /// add a subscription. Returns true if `key` did not have any subscribers before
    pub fn subscribe (&mut self, remote_addr: SocketAddr, key: K)->bool {
        self.conn_subs.entry( remote_addr).or_default().insert( key.clone());
        let subs = self.subscribers.entry( key).or_default();
        let was_empty = subs.is_empty();
        subs.insert( remote_addr);
        was_empty
    }

    /// remove a subscription. Returns true if `key` was subscribed by `remote_addr` and does not have any subscribers left
    pub fn unsubscribe (&mut self, remote_addr: &SocketAddr, key: &K)->bool {
        if let Some(keys) = self.conn_subs.get_mut( remote_addr) {
            keys.remove( key);
            if keys.is_empty() { self.conn_subs.remove( remote_addr); }
        }
        if let Some(subs) = self.subscribers.get_mut( key) {
            if subs.remove( remote_addr) && subs.is_empty() {
                self.subscribers.remove( key);
                return true
            }
        }
        false
    }

    /// remove all subscriptions of a connection. Returns the keys that don't have any subscribers left
    pub fn remove_connection (&mut self, remote_addr: &SocketAddr)->Vec<K> {
        let keys: Vec<K> = self.conn_subs.get( remote_addr).map( |ks| ks.iter().cloned().collect()).unwrap_or_default();
        keys.into_iter().filter( |k| self.unsubscribe( remote_addr, k)).collect()
    }

    /// the connections that subscribed `key`
    pub fn subscribers (&self, key: &K)->Vec<SocketAddr> {
        self.subscribers.get( key).map( |s| s.iter().copied().collect()).unwrap_or_default()
    }

    pub fn has_subscribers (&self, key: &K)->bool {
        self.subscribers.get( key).map( |s| !s.is_empty()).unwrap_or(false)
    }

    pub fn is_subscribed (&self, remote_addr: &SocketAddr, key: &K)->bool {
        self.conn_subs.get( remote_addr).map( |ks| ks.contains( key)).unwrap_or(false)
    }

    /// the keys subscribed by a connection
    pub fn connection_keys (&self, remote_addr: &SocketAddr)->Vec<K> {
        self.conn_subs.get( remote_addr).map( |ks| ks.iter().cloned().collect()).unwrap_or_default()
    }

    /// number of keys subscribed by a connection
    pub fn connection_count (&self, remote_addr: &SocketAddr)->usize {
        self.conn_subs.get( remote_addr).map( |ks| ks.len()).unwrap_or(0)
    }

    /// all keys that have subscribers
    pub fn keys (&self)->impl Iterator<Item=&K> {
        self.subscribers.keys()
    }

    /// all connections that have subscriptions
    pub fn connections (&self)->impl Iterator<Item=&SocketAddr> {
        self.conn_subs.keys()
    }

    /// the union of subscribers of the given keys
    pub fn subscribers_of<'a> (&self, keys: impl Iterator<Item=&'a K>)->Vec<SocketAddr> where K: 'a {
        let mut addrs: HashSet<SocketAddr> = HashSet::new();
        for k in keys {
            if let Some(subs) = self.subscribers.get( k) { addrs.extend( subs.iter()) }
        }
        addrs.into_iter().collect()
    }
}
