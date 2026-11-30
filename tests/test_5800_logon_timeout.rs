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
// test_5800_logon_timeout()
//-----------------------------------------------------------------------------

use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(1);

/// How long a connect that runs out of the timeout may take: the timeout,
/// then the retry delay (1 s by default) the crate waits after the last
/// attempt too.
const MAX_ELAPSED: Duration = Duration::from_secs(3);

/// Starts a listener that accepts TCP connections, sends each one the given
/// bytes and then nothing more, and returns its address.
fn stalling_listener(bytes: &'static [u8]) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let mut accepted = Vec::new();
        for mut stream in listener.incoming().flatten() {
            stream.write_all(bytes).unwrap();
            accepted.push(stream);
        }
    });
    address
}

/// Starts a listener that accepts TCP connections and never answers them,
/// and returns its address.
fn silent_listener() -> SocketAddr {
    stalling_listener(&[])
}

/// Runs the connect in its own thread, so that a connect that never returns
/// fails the test instead of hanging it, and returns its error and how long
/// it took.
fn connect_error(
    connect: impl FnOnce() -> Result<(), oracledb::Error> + Send + 'static,
) -> (oracledb::Error, Duration) {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let started = Instant::now();
        let result = connect();
        let _ = sender.send((result, started.elapsed()));
    });
    let (result, elapsed) = receiver
        .recv_timeout(TIMEOUT * 10)
        .expect("the connect outlived the transport connect timeout");
    (result.unwrap_err(), elapsed)
}

#[test]
/// Tests that the transport connect timeout bounds the whole logon: a server
/// that accepts the TCP connection and never answers fails the connect once
/// the timeout has passed, as a TCP connect that runs out of it does.
fn test_5800() {
    let config = oracledb::Config::default()
        .set_credentials("unused", "unused")
        .set_connect_string(&format!("{}/unused", silent_listener()))
        .unwrap()
        .set_transport_connect_timeout(Some(TIMEOUT));
    let (error, elapsed) =
        connect_error(move || oracledb::connect(config).map(|_| ()));
    assert!(
        matches!(error.kind(), oracledb::ErrorKind::CallTimeoutExceeded),
        "{error}"
    );
    assert!(
        elapsed >= TIMEOUT && elapsed < MAX_ELAPSED,
        "connect() took {elapsed:?}"
    );
}

#[test]
/// Tests that the transport connect timeout bounds the whole logon of a
/// pooled connection: when the server accepts the TCP connection and never
/// answers, acquire fails once the timeout has passed.
fn test_5801() {
    let config = oracledb::PoolConfig::default()
        .set_credentials("unused", "unused")
        .set_connect_string(&format!("{}/unused", silent_listener()))
        .unwrap()
        .set_transport_connect_timeout(Some(TIMEOUT))
        .set_min_connections(0)
        .set_max_connections(1);
    let mut pool = oracledb::create_pool(config).unwrap();
    let (error, elapsed) = connect_error(move || {
        let result = pool.acquire().map(|_| ());
        pool.close().unwrap();
        result
    });
    assert!(
        matches!(error.kind(), oracledb::ErrorKind::CallTimeoutExceeded),
        "{error}"
    );
    assert!(
        elapsed >= TIMEOUT && elapsed < MAX_ELAPSED,
        "acquire() took {elapsed:?}"
    );
}

#[test]
/// Tests that a connect moves on cleanly to the next description when the
/// server of the first one stalls in the middle of a packet: the bytes it
/// sent are not read as the start of the next server's answer.
fn test_5802() -> Result<(), oracledb::Error> {
    let test_config = oracledb::get_test_config();
    let real_descriptor = test_config.config.get_connect_descriptor();
    assert!(real_descriptor.starts_with("(DESCRIPTION="), "{real_descriptor}");
    let stalling = stalling_listener(&[0x00, 0x20, 0x00]);
    let config = oracledb::Config::default()
        .set_credentials(&test_config.user, &test_config.password)
        .set_connect_string(&format!(
            "(DESCRIPTION_LIST=\
             (DESCRIPTION=(ADDRESS=(PROTOCOL=tcp)(HOST={})(PORT={}))\
             (CONNECT_DATA=(SERVICE_NAME=unused))){real_descriptor})",
            stalling.ip(),
            stalling.port()
        ))?
        .set_transport_connect_timeout(Some(TIMEOUT));
    let conn = oracledb::connect(config)?;
    let row = conn.query_row("select 5802 from dual", &[])?;
    assert_eq!(row.get::<usize>(0)?, 5802);
    Ok(())
}
