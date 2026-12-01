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
// test_6000_session_callback()
//-----------------------------------------------------------------------------

use std::sync::Arc;
use std::sync::Mutex;

mod common;

fn pool_config(
    max_connections: usize,
) -> Result<oracledb::PoolConfig, oracledb::Error> {
    let test_config = oracledb::get_test_config();
    Ok(oracledb::PoolConfig::default()
        .set_credentials(&test_config.user, &test_config.password)
        .set_connect_string(&test_config.connect_string)?
        .set_min_connections(0)
        .set_max_connections(max_connections)
        .set_connection_increment(1))
}

#[test]
/// Tests that the session callback runs once for each new session, on its
/// first acquire, and not when the session is acquired again.
fn test_6000() -> Result<(), oracledb::Error> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let config = pool_config(2)?.set_session_callback(move |conn| {
        recorded.lock().unwrap().push(conn.session_id()?);
        Ok(())
    });
    let pool = oracledb::create_pool(config)?;

    let first = pool.acquire()?;
    let first_sid = first.session_id()?;
    assert_eq!(*calls.lock().unwrap(), vec![first_sid]);
    drop(first);

    let first = pool.acquire()?;
    assert_eq!(first.session_id()?, first_sid);
    let second = pool.acquire()?;
    let second_sid = second.session_id()?;
    assert_eq!(*calls.lock().unwrap(), vec![first_sid, second_sid]);
    drop(first);
    drop(second);

    let first = pool.acquire()?;
    let second = pool.acquire()?;
    first.ping()?;
    second.ping()?;
    assert_eq!(*calls.lock().unwrap(), vec![first_sid, second_sid]);
    Ok(())
}

#[test]
/// Tests that a failing session callback makes acquire() fail with its
/// error, gives the session back to the pool and runs again on that session's
/// next acquire.
fn test_6001() -> Result<(), oracledb::Error> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let config = pool_config(1)?.set_session_callback(move |conn| {
        let mut calls = recorded.lock().unwrap();
        calls.push(conn.session_id()?);
        if calls.len() == 1 {
            conn.execute("select 1 / 0 from dual", &[])?;
        }
        Ok(())
    });
    let pool = oracledb::create_pool(config)?;

    let err = pool.acquire().expect_err("the session callback must fail");
    assert_eq!(err.db_error_code(), Some(1476));
    assert_eq!(pool.busy_count()?, 0);

    let conn = pool.acquire()?;
    let sid = conn.session_id()?;
    assert_eq!(*calls.lock().unwrap(), vec![sid, sid]);
    drop(conn);

    let conn = pool.acquire()?;
    conn.ping()?;
    assert_eq!(*calls.lock().unwrap(), vec![sid, sid]);
    Ok(())
}
