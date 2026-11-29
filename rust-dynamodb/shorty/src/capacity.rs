//! Collects `ReturnConsumedCapacity` results for `--show-capacity`.

use std::sync::{Arc, Mutex};

use aws_sdk_dynamodb::types::{ConsumedCapacity, ReturnConsumedCapacity};

/// Which unit an operation consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Read,
    Write,
}

impl Unit {
    fn label(self) -> &'static str {
        match self {
            Unit::Read => "RCU",
            Unit::Write => "WCU",
        }
    }
}

struct Entry {
    operation: String,
    unit: Unit,
    total: f64,
    /// Per-index share of `total`, e.g. `("GSI1", 1.0)`.
    indexes: Vec<(String, f64)>,
}

/// Cheap to clone; clones share the same log.
#[derive(Clone, Default)]
pub struct Meter {
    enabled: bool,
    entries: Arc<Mutex<Vec<Entry>>>,
}

impl Meter {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Value for each request's `.return_consumed_capacity(..)`.
    /// `INDEXES` is `TOTAL` plus a table/index breakdown.
    pub fn level(&self) -> ReturnConsumedCapacity {
        if self.enabled {
            ReturnConsumedCapacity::Indexes
        } else {
            ReturnConsumedCapacity::None
        }
    }

    pub fn record(&self, operation: &str, unit: Unit, consumed: Option<&ConsumedCapacity>) {
        let Some(consumed) = consumed.filter(|_| self.enabled) else {
            return;
        };
        let indexes = consumed
            .global_secondary_indexes()
            .into_iter()
            .flatten()
            .map(|(name, c)| (name.clone(), c.capacity_units().unwrap_or(0.0)))
            .collect();

        self.entries
            .lock()
            .expect("capacity log poisoned")
            .push(Entry {
                operation: operation.to_string(),
                unit,
                total: consumed.capacity_units().unwrap_or(0.0),
                indexes,
            });
    }

    /// Prints to stderr so stdout stays clean for scripts.
    pub fn report(&self) {
        let entries = self.entries.lock().expect("capacity log poisoned");
        if entries.is_empty() {
            return;
        }

        eprintln!("consumed capacity:");
        for e in entries.iter() {
            let breakdown: String = e
                .indexes
                .iter()
                .map(|(name, units)| format!(" (of which {name}: {units:.1})"))
                .collect();
            eprintln!(
                "  {:<24} {:>5.1} {}{breakdown}",
                e.operation,
                e.total,
                e.unit.label()
            );
        }
        for unit in [Unit::Read, Unit::Write] {
            let sum: f64 = entries
                .iter()
                .filter(|e| e.unit == unit)
                .map(|e| e.total)
                .sum();
            if sum > 0.0 {
                eprintln!("  {:<24} {sum:>5.1} {}", "total", unit.label());
            }
        }
    }
}
