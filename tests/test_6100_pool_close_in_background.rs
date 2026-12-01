//-----------------------------------------------------------------------------
// Copyright (c) 2026, Oracle and/or its affiliates.
//
// This software is dual-licensed to you under the Universal Permissive License
// (UPL) 1.0 as shown at https://oss.oracle.com/licenses/upl and Apache License
// 2.0 as shown at http://www.apache.org/licenses/LICENSE-2.0. You may choose
// either license.
//
// If you elect to accept the software under the Apache License, Version 2.0,
// the following applies:
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//    https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//-----------------------------------------------------------------------------

//-----------------------------------------------------------------------------
// test_6100_pool_close_in_background()
//-----------------------------------------------------------------------------

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

mod common;

const TIMEOUT: Duration = Duration::from_secs(1);

/// A TCP proxy to the database that can go silent: it then stops passing
/// anything on, in either direction, while every connection stays open, so
/// that the database looks like a server that stopped answering.
struct Proxy {
    address: SocketAddr,
    silent: Arc<AtomicBool>,
}

impl Proxy {
    fn start(database: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let silent = Arc::new(AtomicBool::new(false));
        let proxy_silent = silent.clone();
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let server = TcpStream::connect(database).unwrap();
                pump(
                    client.try_clone().unwrap(),
                    server.try_clone().unwrap(),
                    proxy_silent.clone(),
                );
                pump(server, client, proxy_silent.clone());
            }
        });
        Self { address, silent }
    }

    fn go_silent(&self) {
        self.silent.store(true, Ordering::SeqCst);
    }
}

/// Passes on what `from` sends to `to` until either side closes, dropping it
/// instead once the proxy has gone silent.
fn pump(mut from: TcpStream, mut to: TcpStream, silent: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if !silent.load(Ordering::SeqCst)
                && to.write_all(&buf[..n]).is_err()
            {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
}

/// Returns the configuration of a pool on the given connect string that
/// grows one connection at a time up to the given maximum.
fn pool_config(
    connect_string: &str,
    max_connections: usize,
) -> Result<oracledb::PoolConfig, oracledb::Error> {
    let test_config = oracledb::get_test_config();
    Ok(oracledb::PoolConfig::default()
        .set_credentials(&test_config.user, &test_config.password)
        .set_connect_string(connect_string)?
        .set_min_connections(0)
        .set_max_connections(max_connections)
        .set_connection_increment(1))
}

/// Returns a proxy to the test database and a pool through it that grows one
/// connection at a time up to the given maximum.
fn pool_through_proxy(
    max_connections: usize,
) -> Result<(Proxy, oracledb::Pool), oracledb::Error> {
    let test_config = oracledb::get_test_config();
    let (database, service) = test_config
        .connect_string
        .split_once('/')
        .expect("the test connect string is host:port/service_name");
    let database = database.to_socket_addrs().unwrap().next().unwrap();
    let proxy = Proxy::start(database);
    let pool = oracledb::create_pool(pool_config(
        &format!("{}/{service}", proxy.address),
        max_connections,
    )?)?;
    Ok((proxy, pool))
}

/// Returns the session id and serial number identifying a session.
fn session(
    conn: &oracledb::Connection,
) -> Result<(usize, usize), oracledb::Error> {
    Ok((conn.session_id()?, conn.serial_num()?))
}

/// Returns whether the given session is still logged on to the database.
fn is_logged_on(
    admin_conn: &oracledb::Connection,
    (session_id, serial_num): (usize, usize),
) -> Result<bool, oracledb::Error> {
    let row = admin_conn.query_row(
        "select count(*) from v$session where sid = :1 and serial# = :2",
        &[&(session_id as i64), &(serial_num as i64)],
    )?;
    Ok(row.get::<i64>(0)? > 0)
}

/// Waits up to ten seconds for the given handle to finish.
fn wait_until_finished(handle: &oracledb::PoolCloseHandle) {
    let started = Instant::now();
    while !handle.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the pool did not finish closing"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
/// Tests that close_in_background() closes the pool: the pool can no longer
/// be used, and once the handle has finished, every connection the pool held
/// is logged off.
fn test_6100() -> Result<(), oracledb::Error> {
    let admin_conn = common::admin_conn();
    let test_config = oracledb::get_test_config();
    let mut pool =
        oracledb::create_pool(pool_config(&test_config.connect_string, 2)?)?;
    let first = pool.acquire()?;
    let second = pool.acquire()?;
    let sessions = [session(&first)?, session(&second)?];
    drop(first);
    drop(second);

    let handle = pool.close_in_background(TIMEOUT)?;
    assert!(pool.acquire().is_err());
    wait_until_finished(&handle);
    handle.join();
    for session in sessions {
        assert!(!is_logged_on(&admin_conn, session)?, "{session:?}");
    }
    Ok(())
}

#[test]
/// Tests that close_in_background() fails like close() while a connection is
/// checked out of the pool, and leaves the pool open and usable.
fn test_6101() -> Result<(), oracledb::Error> {
    let test_config = oracledb::get_test_config();
    let mut pool =
        oracledb::create_pool(pool_config(&test_config.connect_string, 2)?)?;
    let mut busy = pool.acquire()?;

    let error = pool.close_in_background(TIMEOUT).unwrap_err();
    assert!(
        matches!(error.kind(), oracledb::ErrorKind::PoolHasBusyConnections),
        "{error}"
    );
    busy.ping()?;
    let mut other = pool.acquire()?;
    other.ping()?;
    assert_eq!(pool.busy_count()?, 2);
    busy.close()?;
    other.close()?;
    pool.close_in_background(TIMEOUT)?.join();
    Ok(())
}

#[test]
/// Tests that close_in_background() returns at once when the database has
/// stopped answering, and that its handle finishes once the connection has
/// run out of the timeout to log off.
fn test_6102() -> Result<(), oracledb::Error> {
    let (proxy, mut pool) = pool_through_proxy(1)?;
    pool.acquire()?.ping()?;
    proxy.go_silent();

    let started = Instant::now();
    let handle = pool.close_in_background(TIMEOUT)?;
    assert!(started.elapsed() < TIMEOUT / 10, "{:?}", started.elapsed());
    assert!(!handle.is_finished());
    wait_until_finished(&handle);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= TIMEOUT && elapsed < TIMEOUT + TIMEOUT / 2,
        "the pool took {elapsed:?} to close"
    );
    Ok(())
}

#[test]
/// Tests that close_in_background() closes a pool of several connections
/// within one timeout when the database has stopped answering: the timeout
/// bounds the whole close, not each logoff.
fn test_6103() -> Result<(), oracledb::Error> {
    const CONNECTIONS: usize = 3;
    let (proxy, mut pool) = pool_through_proxy(CONNECTIONS)?;
    let conns = (0..CONNECTIONS)
        .map(|_| pool.acquire())
        .collect::<Result<Vec<_>, _>>()?;
    for conn in &conns {
        conn.ping()?;
    }
    drop(conns);
    assert_eq!(pool.open_count()?, CONNECTIONS);
    proxy.go_silent();

    let started = Instant::now();
    let handle = pool.close_in_background(TIMEOUT)?;
    wait_until_finished(&handle);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= TIMEOUT && elapsed < TIMEOUT + TIMEOUT / 2,
        "the pool took {elapsed:?} to close"
    );
    Ok(())
}
