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
// mod.rs
//
// Main module for the pool submodule.
//-----------------------------------------------------------------------------

mod contents;
mod manager;

use std::fmt;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::config::PoolConfig;
use crate::config::SessionCallback;
use crate::connection::Connection;
use crate::error::Error;
use contents::PoolAcquireResponse;
use contents::PoolContents;
pub(crate) use contents::PoolContentsRef;
use manager::PoolManager;
use manager::PoolManagerRequest;

/// Represents a connection pool which manages connections. It is created by
/// calling [create_pool()](`crate::create_pool`).
pub struct Pool {
    contents_ref: PoolContentsRef,
    bg_task: Option<thread::JoinHandle<()>>,
    session_callback: Option<SessionCallback>,
}

impl Pool {
    /// Checks to see that the pool is open and returns an error if it is not.
    fn check_open(&self) -> Result<(), Error> {
        if self.bg_task.is_some() {
            Ok(())
        } else {
            Err(Error::pool_not_open())
        }
    }

    /// Creates a new pool and returns it.
    pub(crate) fn create(config: PoolConfig) -> Result<Self, Error> {
        config.validate()?;
        let actual_config = config.set_pool_id_and_cclass();
        let manager_config = actual_config.clone();
        let session_callback = actual_config.session_callback().cloned();
        let (tx, rx) = mpsc::channel();
        let contents = PoolContents::new(actual_config, tx);
        let contents_ref =
            std::sync::Arc::new(std::sync::Mutex::new(contents));
        let manager_contents_ref = contents_ref.clone();
        let bg_task = thread::spawn(move || {
            let mut manager =
                PoolManager::new(manager_contents_ref, rx, manager_config);
            manager.run();
        });
        Ok(Self { contents_ref, bg_task: Some(bg_task), session_callback })
    }

    /// Returns a connection from the pool. If the connection is new and a
    /// session callback was set with
    /// [PoolConfig::set_session_callback()](`crate::PoolConfig::set_session_callback`),
    /// the callback is called first and its error, if any, is returned.
    pub fn acquire(&self) -> Result<Connection, Error> {
        self.check_open()?;
        let resp = self.contents_ref.lock()?.acquire();
        let conn_impl_result = match resp {
            PoolAcquireResponse::Connection(result) => result,
            PoolAcquireResponse::Wait(channel) => channel.recv().unwrap(),
        };
        Connection::create_pooled(
            conn_impl_result?,
            &self.contents_ref,
            self.session_callback.as_ref(),
        )
    }

    /// Returns the number of busy connections in the pool, or an error if the
    /// pool has been closed.
    pub fn busy_count(&self) -> Result<usize, Error> {
        self.check_open()?;
        Ok(self.contents_ref.lock()?.busy_count())
    }

    /// Closes the pool and makes it unusable now instead of when the
    /// pool is dropped.
    pub fn close(&mut self) -> Result<(), Error> {
        self.check_open()?;
        self.contents_ref.lock()?.close()?;
        if let Some(handle) = self.bg_task.take() {
            let _ = handle.join();
        }
        Ok(())
    }

    /// Closes the pool like [Pool::close()], but without waiting for its
    /// connections to be closed: the pool's background thread closes them and
    /// then ends, and this method returns at once. The returned handle tells
    /// when that thread has ended.
    ///
    /// The timeout bounds the close as a whole: the connections log off one
    /// after the other within it, and those still open when it runs out are
    /// closed without logging off, so the background thread always ends.
    /// The thread first finishes the work it was given before the close, which
    /// the timeout does not bound: a connection being created, or a
    /// connection dropped from the pool being logged off.
    ///
    /// Like [Pool::close()], it returns an error if a connection is still
    /// checked out of the pool, and the pool stays open and usable.
    pub fn close_in_background(
        &mut self,
        timeout: Duration,
    ) -> Result<PoolCloseHandle, Error> {
        self.check_open()?;
        self.contents_ref.lock()?.close_in_background(timeout)?;
        let bg_task = self.bg_task.take().unwrap();
        Ok(PoolCloseHandle { bg_task })
    }

    /// Returns the number of open connections in the pool, or an error if the
    /// pool has been closed.
    pub fn open_count(&self) -> Result<usize, Error> {
        self.check_open()?;
        Ok(self.contents_ref.lock()?.open_count())
    }
}

/// The background thread of a pool closed with
/// [Pool::close_in_background()], which closes the pool's connections.
/// Dropping the handle lets the thread finish on its own.
#[derive(Debug)]
pub struct PoolCloseHandle {
    bg_task: thread::JoinHandle<()>,
}

impl PoolCloseHandle {
    /// Returns whether the pool's connections have all been closed and its
    /// background thread has ended.
    pub fn is_finished(&self) -> bool {
        self.bg_task.is_finished()
    }

    /// Waits until the pool's connections have all been closed and its
    /// background thread has ended.
    pub fn join(self) {
        let _ = self.bg_task.join();
    }
}

impl fmt::Debug for Pool {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut s = f.debug_struct("Pool");
        s.field("bg_task", &self.bg_task);
        match self.contents_ref.try_lock() {
            Ok(guard) => s.field("contents", &*guard),
            Err(_) => s.field("contents", &format_args!("<locked>")),
        };
        s.finish()
    }
}

impl Drop for Pool {
    /// Called when the pool is being dropped. Since connections checked out of
    /// the pool have a reference to the pool the only time this will be called
    /// is when all connections have been checked into the pool. A simple close
    /// is sufficient in that case.
    fn drop(&mut self) {
        let _ = self.close();
    }
}
