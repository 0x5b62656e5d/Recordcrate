use crate::Error;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const CANCELLED: &str = "Query cancelled";

pub struct Queries<T> {
    pub running: Mutex<HashMap<String, Running<T>>>,
}

pub struct Running<T> {
    pub cancelled: bool,
    pub handle: Option<T>,
}

impl<T> Queries<T> {
    pub fn register(&self, id: &str) -> Result<(), Error> {
        let mut running = self.lock();
        if running.contains_key(id) {
            return Err(format!("Query {} is already running", id).into());
        }

        running.insert(
            id.to_string(),
            Running {
                cancelled: false,
                handle: None,
            },
        );

        Ok(())
    }

    pub fn start(&self, id: &str, handle: T) -> Result<(), Error> {
        let mut running = self.lock();
        match running.get_mut(id) {
            Some(query) if query.cancelled => Err(CANCELLED.into()),
            Some(query) => {
                query.handle = Some(handle);

                Ok(())
            }
            None => Err(format!("Query {} is not registered", id).into()),
        }
    }

    pub fn cancel<R>(&self, id: &str, interrupt: impl FnOnce(&T) -> R) -> Option<R> {
        let mut running = self.lock();
        let query: &mut Running<T> = running.get_mut(id)?;
        query.cancelled = true;

        query.handle.as_ref().map(interrupt)
    }

    pub fn cancelled(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|query| query.cancelled)
    }

    pub fn finish<V>(&self, id: &str, outcome: Result<V, Error>) -> Result<V, Error> {
        let cancelled: bool = match self.lock().remove(id) {
            Some(query) => query.cancelled,
            None => false,
        };

        match outcome {
            Err(_) if cancelled => Err(CANCELLED.into()),
            outcome => outcome,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Running<T>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T> Default for Queries<T> {
    fn default() -> Queries<T> {
        Queries {
            running: Mutex::new(HashMap::new()),
        }
    }
}
