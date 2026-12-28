//! Opt-in network adapters over the same embedded database.
//!
//! Each listener owns its runtime thread. The database retains the stop handle
//! so closing it settles listeners before closing the shared engine.
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use boltffi::export;
use tokio::sync::oneshot;
use trixdb::{Database, TnsOptions};

use crate::{TrixDatabase, TrixError};

pub(crate) enum Protocol {
    Mysql,
    Tns {
        service_name: String,
        timestamps_as_date: bool,
    },
}

struct Running {
    stop: oneshot::Sender<u64>,
    thread: JoinHandle<Result<(), String>>,
}

pub(crate) struct ListenerInner {
    address: SocketAddr,
    running: Mutex<Option<Running>>,
}

impl ListenerInner {
    fn stop(&self, grace_millis: u64) -> Result<(), TrixError> {
        // Keep the lock until the join completes so a concurrent database close
        // cannot close the engine while another caller is still stopping it.
        let mut running = self
            .running
            .lock()
            .map_err(|_| TrixError::internal("listener lock poisoned"))?;
        let Some(Running { stop, thread }) = running.take() else {
            return Ok(());
        };
        let _ = stop.send(grace_millis);
        thread
            .join()
            .map_err(|_| TrixError::internal("listener thread failed"))?
            .map_err(TrixError::internal)
    }

    fn is_running(&self) -> bool {
        self.running
            .lock()
            .map(|state| state.is_some())
            .unwrap_or(false)
    }
}

#[export]
pub struct TrixListener {
    inner: Arc<ListenerInner>,
}

#[export]
impl TrixListener {
    pub fn local_address(&self) -> String {
        self.inner.address.to_string()
    }

    /// Stop accepting and settle active sessions and workers within the grace period.
    pub fn close_checked(&self, grace_millis: u64) -> Result<(), TrixError> {
        if grace_millis > 30_000 {
            return Err(TrixError::internal(
                "listener grace exceeds 30000 milliseconds",
            ));
        }
        self.inner.stop(grace_millis)
    }
}

impl Drop for TrixListener {
    fn drop(&mut self) {
        // Explicit close reports failures; dropping is an immediate best effort.
        let _ = self.inner.stop(0);
    }
}

fn run_listener(
    db: Database,
    socket: TcpListener,
    protocol: Protocol,
    ready: mpsc::SyncSender<Result<SocketAddr, String>>,
    stopped: oneshot::Receiver<u64>,
) -> Result<(), String> {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return Err(error.to_string());
        }
    };
    let result = runtime.block_on(async move {
        let address = socket.local_addr().map_err(|e| e.to_string())?;
        match protocol {
            Protocol::Mysql => {
                let listener = db
                    .serve_mysql_with_listener(socket, Default::default())
                    .await
                    .map_err(|e| e.to_string());
                let listener = match listener {
                    Ok(listener) => listener,
                    Err(error) => {
                        let _ = ready.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                let grace = if ready.send(Ok(address)).is_ok() {
                    stopped.await.unwrap_or(0)
                } else {
                    0
                };
                let report = listener.shutdown(Duration::from_millis(grace)).await;
                // Pools keep idle connections, and clients leave without a
                // goodbye. Only work that still runs is a failure to settle.
                if report.outstanding_workers != 0 {
                    return Err(format!("MySQL listener did not settle: {report:?}"));
                }
            }
            Protocol::Tns {
                service_name,
                timestamps_as_date,
            } => {
                let options = TnsOptions {
                    service_name,
                    timestamps_as_date,
                    ..Default::default()
                };
                let listener = db
                    .serve_tns_with_listener(socket, options)
                    .await
                    .map_err(|e| e.to_string());
                let listener = match listener {
                    Ok(listener) => listener,
                    Err(error) => {
                        let _ = ready.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                let grace = if ready.send(Ok(address)).is_ok() {
                    stopped.await.unwrap_or(0)
                } else {
                    0
                };
                let report = listener
                    .shutdown(Duration::from_millis(grace))
                    .await
                    .map_err(|e| e.to_string())?;
                if report.outstanding_workers != 0 {
                    return Err(format!("TNS listener did not settle: {report}"));
                }
            }
        }
        Ok(())
    });
    // A timed-out blocking worker must not make runtime destruction wait forever.
    runtime.shutdown_timeout(Duration::ZERO);
    result
}

impl TrixDatabase {
    pub(crate) fn start_listener(
        &self,
        address: String,
        protocol: Protocol,
    ) -> Result<TrixListener, TrixError> {
        // Hold the database read lock until registration. A concurrent close
        // takes the write lock before draining the listener registry.
        let guard = self
            .inner
            .read()
            .map_err(|_| TrixError::internal("database lock poisoned"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| TrixError::handle_closed("database"))?
            .clone();
        let mut listeners = self
            .listeners
            .lock()
            .map_err(|_| TrixError::internal("listener registry poisoned"))?;
        listeners.retain(|listener| listener.is_running());
        let socket = TcpListener::bind(&address).map_err(|e| TrixError::internal(e.to_string()))?;
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("trixdb-listener".into())
            .spawn(move || run_listener(db, socket, protocol, ready_tx, stopped))
            .map_err(|e| TrixError::internal(e.to_string()))?;
        let address = match ready_rx.recv() {
            Ok(Ok(address)) => address,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(TrixError::internal(error));
            }
            Err(_) => {
                let _ = thread.join();
                return Err(TrixError::internal("listener failed during startup"));
            }
        };
        let inner = Arc::new(ListenerInner {
            address,
            running: Mutex::new(Some(Running { stop, thread })),
        });
        listeners.push(Arc::clone(&inner));
        Ok(TrixListener { inner })
    }

    pub(crate) fn stop_listeners(&self) -> Result<(), TrixError> {
        let listeners = {
            let mut listeners = self
                .listeners
                .lock()
                .map_err(|_| TrixError::internal("listener registry poisoned"))?;
            std::mem::take(&mut *listeners)
        };
        let mut error = None;
        for listener in listeners {
            if let Err(e) = listener.stop(5_000) {
                error.get_or_insert(e);
            }
        }
        error.map_or(Ok(()), Err)
    }
}

impl Drop for TrixDatabase {
    fn drop(&mut self) {
        let _ = self.stop_listeners();
    }
}
