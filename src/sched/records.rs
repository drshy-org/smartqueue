//! What is only kept to be shown.

use super::Scheduler;
use crate::core::load::RunLoad;
use crate::core::model::JobId;
use crate::ports::{Records, StoreError};

impl<E, P, S: Records, C, M> Scheduler<E, P, S, C, M> {
    pub fn save_load(&mut self, job: JobId, n: u32, load: &RunLoad) -> Result<(), StoreError> {
        self.store.save_load(job, n, load)
    }
}
