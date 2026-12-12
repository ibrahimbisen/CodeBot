use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

const LIMIT: usize = 500;

static PLAN_DELIVERIES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn mark(delivery_id: &str) {
    if delivery_id.is_empty() {
        return;
    }
    let mut ids = PLAN_DELIVERIES.lock().unwrap_or_else(PoisonError::into_inner);
    if !ids.iter().any(|id| id == delivery_id) {
        ids.push_back(delivery_id.to_string());
    }
    while ids.len() > LIMIT {
        ids.pop_front();
    }
}

pub fn requested(delivery_id: &str) -> bool {
    PLAN_DELIVERIES.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|id| id == delivery_id)
}
