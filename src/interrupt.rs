use crate::cancellation::Cancellation;
use signal_hook::{SigId, consts::SIGINT, flag, low_level};
use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, RecvTimeoutError, Sender},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct Interrupt {
    cancellation: Arc<Cancellation>,
    registration: SigId,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Interrupt {
    pub fn start() -> io::Result<Self> {
        let received = Arc::new(AtomicBool::new(false));
        let registration = flag::register(SIGINT, Arc::clone(&received))?;
        let cancellation = Arc::new(Cancellation::default());
        let target = Arc::clone(&cancellation);
        let (stop, done) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("eirene-sigint".into())
            .spawn(move || {
                loop {
                    if received.load(Ordering::SeqCst) {
                        target.cancel();
                        break;
                    }
                    if done.recv_timeout(Duration::from_millis(10))
                        != Err(RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            });
        match worker {
            Ok(worker) => Ok(Self {
                cancellation,
                registration,
                stop,
                worker: Some(worker),
            }),
            Err(error) => {
                low_level::unregister(registration);
                Err(error)
            }
        }
    }

    pub fn cancellation(&self) -> &Cancellation {
        &self.cancellation
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        low_level::unregister(self.registration);
    }
}
