//! For tests, which must never reach the system of whoever runs them.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use uuid::Uuid;

use super::{Entry, System};

#[derive(Default)]
pub struct Fake {
    pub entries: Mutex<Vec<Entry>>,
    pub problem: Mutex<Option<String>>,
}

impl System for Fake {
    fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap().clone()
    }

    fn install(&self, entry: &Entry) -> Result<(), String> {
        if let Some(problem) = self.problem() {
            return Err(problem);
        }
        self.remove(entry.id)?;
        self.entries.lock().unwrap().push(entry.clone());
        Ok(())
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        self.entries.lock().unwrap().retain(|entry| entry.id != id);
        Ok(())
    }

    fn installed(&self) -> Result<Vec<Uuid>, String> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.id)
            .collect())
    }

    fn next_runs(&self) -> Result<HashMap<Uuid, SystemTime>, String> {
        let next = SystemTime::now() + Duration::from_secs(3600);
        Ok(self.installed()?.into_iter().map(|id| (id, next)).collect())
    }
}
