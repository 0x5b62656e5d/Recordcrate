use crate::Error;
use crate::engines::Batch;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::time::Instant;

pub const CLOSED: &str = "This result is closed. Run the statement again.";
const IDLE: Duration = Duration::from_secs(600);

pub trait Rest: Send + 'static {
    fn fetch(&mut self, limit: usize) -> impl Future<Output = Result<Batch, Error>> + Send;

    fn release(self) -> impl Future<Output = ()> + Send;
}

pub struct Results<T> {
    held: Mutex<HashMap<String, Arc<Held<T>>>>,
}

struct Held<T> {
    rest: tokio::sync::Mutex<Option<T>>,
    session: Option<String>,
    touched: Mutex<Instant>,
}

impl<T: Rest> Results<T> {
    pub fn keep(self: &Arc<Self>, id: &str, session: Option<&str>, rest: T) {
        let held: Arc<Held<T>> = Arc::new(Held {
            rest: tokio::sync::Mutex::new(Some(rest)),
            session: session.map(str::to_string),
            touched: Mutex::new(Instant::now()),
        });
        let replaced: Option<Arc<Held<T>>> = self.lock().insert(id.to_string(), Arc::clone(&held));
        if let Some(replaced) = replaced {
            tokio::spawn(async move { replaced.release().await });
        }
        log::info!("Kept the rest of result {}", id);

        tokio::spawn(watch(
            Arc::downgrade(self),
            Arc::downgrade(&held),
            id.to_string(),
        ));
    }

    pub fn holds(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    pub fn session(&self, id: &str) -> Option<String> {
        self.lock().get(id).and_then(|held| held.session.clone())
    }

    pub async fn fetch(&self, id: &str, limit: usize) -> Result<Batch, Error> {
        let held: Arc<Held<T>> = self.lock().get(id).cloned().ok_or(CLOSED)?;
        let mut slot: tokio::sync::MutexGuard<'_, Option<T>> = held.rest.lock().await;
        let rest: &mut T = slot.as_mut().ok_or(CLOSED)?;
        held.touch();
        let batch: Result<Batch, Error> = rest.fetch(limit).await;
        held.touch();

        if !matches!(&batch, Ok(batch) if batch.more) {
            self.forget(id, &held);
            if let Some(rest) = slot.take() {
                rest.release().await;
            }
            log::info!("Released result {} after its last rows", id);
        }

        batch
    }

    pub async fn release(&self, id: &str) {
        let held: Option<Arc<Held<T>>> = self.lock().remove(id);
        if let Some(held) = held {
            held.release().await;
            log::info!("Released result {}", id);
        }
    }

    pub async fn release_session(&self, session: Option<&str>) {
        let released: Vec<Arc<Held<T>>> = {
            let mut held = self.lock();
            let ids: Vec<String> = held
                .iter()
                .filter(|(_, held)| held.session.as_deref() == session)
                .map(|(id, _)| id.clone())
                .collect();

            ids.iter().filter_map(|id| held.remove(id)).collect()
        };
        for held in released {
            held.release().await;
        }
    }

    pub async fn release_all(&self) {
        let released: Vec<Arc<Held<T>>> = self.lock().drain().map(|(_, held)| held).collect();
        for held in released {
            held.release().await;
        }
    }

    fn forget(&self, id: &str, held: &Arc<Held<T>>) {
        let mut kept = self.lock();
        if kept
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, held))
        {
            kept.remove(id);
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Held<T>>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Rest> Held<T> {
    async fn release(&self) {
        let rest: Option<T> = self.rest.lock().await.take();
        if let Some(rest) = rest {
            rest.release().await;
        }
    }

    fn touch(&self) {
        *self.touched.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle_until(&self) -> Instant {
        *self.touched.lock().unwrap_or_else(PoisonError::into_inner) + IDLE
    }
}

impl<T> Default for Results<T> {
    fn default() -> Results<T> {
        Results {
            held: Mutex::new(HashMap::new()),
        }
    }
}

async fn watch<T: Rest>(results: Weak<Results<T>>, held: Weak<Held<T>>, id: String) {
    loop {
        let until: Instant = match held.upgrade() {
            Some(held) => held.idle_until(),
            None => return,
        };
        tokio::time::sleep_until(until).await;

        let (Some(results), Some(held)) = (results.upgrade(), held.upgrade()) else {
            return;
        };
        if held.idle_until() > Instant::now() {
            continue;
        }

        results.forget(&id, &held);
        held.release().await;
        log::info!("Released result {} after it sat idle", id);

        return;
    }
}
