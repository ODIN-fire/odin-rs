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

//! tests for the per-connection subscription map

use std::net::SocketAddr;
use odin_server::subscriptions::Subscriptions;

fn addr (port: u16)->SocketAddr { SocketAddr::from( ([127,0,0,1], port)) }

fn sorted<T: Ord> (mut v: Vec<T>)->Vec<T> { v.sort(); v }

#[test]
fn test_subscriptions () {
    let (a, b) = (addr(1), addr(2));
    let mut subs: Subscriptions<String> = Subscriptions::new();

    assert!( subs.subscribe( a, "K1".into()));   // first subscriber
    assert!( !subs.subscribe( b, "K1".into()));  // already subscribed by a
    assert!( subs.subscribe( a, "K2".into()));
    assert!( !subs.subscribe( a, "K2".into()));  // idempotent

    assert_eq!( sorted( subs.subscribers( &"K1".into())), vec![ a, b]);
    assert_eq!( sorted( subs.connection_keys( &a)), vec![ "K1".to_string(), "K2".to_string()]);
    assert_eq!( subs.connection_count( &a), 2);
    assert!( subs.is_subscribed( &b, &"K1".into()) && !subs.is_subscribed( &b, &"K2".into()));
    assert_eq!( sorted( subs.subscribers_of( ["K1".to_string(), "K2".to_string()].iter())), vec![ a, b]);

    assert!( !subs.unsubscribe( &a, &"K1".into())); // b is still subscribed
    assert!( !subs.unsubscribe( &a, &"K1".into())); // not subscribed anymore
    assert!( !subs.unsubscribe( &addr(3), &"K2".into())); // unknown connection
    assert!( subs.has_subscribers( &"K1".into()));

    // removing a connection returns the keys without subscribers
    assert_eq!( subs.remove_connection( &a), vec![ "K2".to_string()]);
    assert_eq!( subs.connections().copied().collect::<Vec<_>>(), vec![ b]);
    assert_eq!( subs.keys().cloned().collect::<Vec<_>>(), vec![ "K1".to_string()]);

    assert!( subs.unsubscribe( &b, &"K1".into())); // last subscriber
    assert_eq!( subs.keys().count(), 0);
    assert_eq!( subs.connections().count(), 0);       // no empty entries left
    assert!( subs.remove_connection( &b).is_empty());
}
