//! The main window's connection to the runtime, on a thread of its own so a slow call
//! never blocks the window. Jobs run in order; their results go back with
//! `slint::invoke_from_event_loop`.

use std::sync::mpsc;

use emberwick_runtime_client::{Client, Error};
use serde_json::Value;

pub trait Rpc: Send {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Error>;
}

/// The runtime of this user, started on demand and reconnected after it went away.
#[derive(Default)]
pub struct Live {
    client: Option<Client>,
}

impl Live {
    fn client(&mut self) -> Result<&mut Client, Error> {
        if self.client.is_none() {
            let mut c = Client::connect()?;
            c.hello(crate::CLIENT_NAME)?;
            self.client = Some(c);
        }
        Ok(self.client.as_mut().expect("just connected"))
    }
}

impl Rpc for Live {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match self.client()?.call(method, params.clone()) {
            // An idle runtime ends after the last client; one that crashed takes the
            // connection with it. Either way a new one answers.
            Err(Error::Io(_) | Error::Protocol(_)) => {
                self.client = None;
                self.client()?.call(method, params)
            }
            other => other,
        }
    }
}

type Job = Box<dyn FnOnce(&mut dyn Rpc) + Send>;

pub struct Worker {
    tx: mpsc::Sender<Job>,
}

impl Worker {
    pub fn spawn(mut rpc: Box<dyn Rpc>) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                job(&mut *rpc);
            }
        });
        Worker { tx }
    }

    pub fn run(&self, job: impl FnOnce(&mut dyn Rpc) + Send + 'static) {
        if self.tx.send(Box::new(job)).is_err() {
            emberwick_core::warn!("Verbindungs-Thread der Verwaltung beendet");
        }
    }
}
