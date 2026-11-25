use crate::Error;
use crate::engines::Column;
use crate::engines::changes::{Dialect, Parameter, Write};
use crate::params::Import;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt::{Display, Formatter};
use std::ops::Range;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_BYTES: usize = 1 << 20;
pub const ENDED: &str = "This import's transaction has already ended";

#[derive(Serialize)]
pub struct Imported {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub inserted: Option<u64>,
}

/// A failure that may have left rows behind, with how many when that is known.
#[derive(Debug)]
pub struct Partial {
    pub inserted: Option<u64>,
    pub message: String,
}

pub struct Transactions<T> {
    pub open: Mutex<HashMap<String, Arc<T>>>,
}

/// Hands out ranges of rows to insert. Once a range fails it halves the range until one row is
/// left, so the caller must undo a failed range before asking for the next one.
pub struct Batches<'a> {
    end: usize,
    exact: bool,
    failed: Option<Error>,
    most: usize,
    rows: &'a [Vec<Option<String>>],
    start: usize,
}

impl Imported {
    pub fn all(rows: usize) -> Imported {
        Imported {
            error: None,
            inserted: Some(rows as u64),
        }
    }
}

impl Partial {
    pub fn known(message: String, inserted: usize) -> Error {
        Partial {
            inserted: Some(inserted as u64),
            message,
        }
        .into()
    }

    pub fn unknown(message: String) -> Error {
        Partial {
            inserted: None,
            message,
        }
        .into()
    }
}

impl Display for Partial {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Partial {}

impl<T> Transactions<T> {
    pub async fn holds(&self, id: &str, connection: &Arc<T>) -> bool {
        self.open
            .lock()
            .await
            .get(id)
            .is_some_and(|open| Arc::ptr_eq(open, connection))
    }

    pub async fn forget(&self, id: &str, connection: &Arc<T>) {
        self.open
            .lock()
            .await
            .retain(|open, held| open != id || !Arc::ptr_eq(held, connection));
    }
}

impl<T> Default for Transactions<T> {
    fn default() -> Transactions<T> {
        Transactions {
            open: Mutex::new(HashMap::new()),
        }
    }
}

impl<'a> Batches<'a> {
    pub fn new(rows: &'a [Vec<Option<String>>], most: usize) -> Batches<'a> {
        Batches {
            end: 0,
            exact: true,
            failed: None,
            most: most.max(1),
            rows,
            start: 0,
        }
    }

    /// For rows that can't be undone, where retrying part of a failed range would insert them twice.
    pub fn inexact(self) -> Batches<'a> {
        Batches {
            exact: false,
            ..self
        }
    }

    pub fn take(&mut self) -> Result<Option<Range<usize>>, Error> {
        if self.start == self.rows.len() {
            return Ok(None);
        }

        let left: usize = self.end.saturating_sub(self.start);
        match self.failed.take() {
            None => Ok(Some(self.start..self.reach())),
            Some(err) if left == 1 => {
                let message: String = format!("Row {}: {}", self.end, err);

                Err(match self.exact {
                    true => message.into(),
                    false => Partial::known(message, self.start),
                })
            }
            Some(err) if !self.exact => Err(Partial::unknown(format!(
                "Rows {}–{}: {}",
                self.start + 1,
                self.end,
                err
            ))),
            failed => {
                self.failed = failed;

                Ok(Some(self.start..self.start + left / 2))
            }
        }
    }

    pub fn settle(&mut self, range: Range<usize>, outcome: Result<(), Error>) {
        match outcome {
            Ok(()) => self.start = range.end,
            Err(err) => {
                self.end = range.end;
                self.failed = Some(err);
            }
        }
    }

    fn reach(&self) -> usize {
        let mut bytes: usize = 0;
        let fitting: usize = self.rows[self.start..]
            .iter()
            .take(self.most)
            .take_while(|row| {
                bytes += row.iter().flatten().map(String::len).sum::<usize>();

                bytes <= MAX_BYTES
            })
            .count();

        self.start + fitting.max(1)
    }
}

pub fn check(params: &Import) -> Result<(), Error> {
    if params.finish.is_some() && params.transaction.is_none() {
        return Err("Finishing an import needs its transaction".into());
    }
    if params.finish.is_some() && params.rows.is_empty() {
        return Ok(());
    }
    if params.columns.is_empty() {
        return Err("Pick at least one column to import".into());
    }
    let mut seen: HashSet<&String> = HashSet::new();
    if let Some(name) = params.columns.iter().find(|name| !seen.insert(name)) {
        return Err(format!("{} is listed twice", name).into());
    }
    for (index, row) in params.rows.iter().enumerate() {
        if row.len() != params.columns.len() {
            return Err(format!(
                "Row {} has {} values for {} columns",
                index + 1,
                row.len(),
                params.columns.len()
            )
            .into());
        }
    }

    Ok(())
}

pub fn positions(columns: &[Column], names: &[String]) -> Result<Vec<usize>, Error> {
    names
        .iter()
        .map(|name| {
            columns
                .iter()
                .position(|column| column.name == *name)
                .ok_or_else(|| format!("Unknown column: {}", name).into())
        })
        .collect()
}

pub fn insert(
    table: &str,
    columns: &[Column],
    positions: &[usize],
    rows: &[Vec<Option<String>>],
    dialect: &Dialect,
) -> Write {
    let names: Vec<String> = positions
        .iter()
        .map(|position| (dialect.quote)(&columns[*position].name))
        .collect();
    let mut parameters: Vec<Parameter> = Vec::new();
    let mut tuples: Vec<String> = Vec::new();
    for row in rows {
        let mut values: Vec<String> = Vec::new();
        for (position, value) in positions.iter().zip(row) {
            let value: &String = match value {
                Some(value) => value,
                None => {
                    values.push("NULL".to_string());

                    continue;
                }
            };
            parameters.push(Parameter {
                column: *position,
                value: value.clone(),
            });
            values.push((dialect.placeholder)(
                parameters.len(),
                &columns[*position],
                true,
            ));
        }
        tuples.push(format!("({})", values.join(", ")));
    }

    Write {
        checked: false,
        parameters,
        preview: String::new(),
        sql: format!(
            "INSERT INTO {} ({}) VALUES {}",
            table,
            names.join(", "),
            tuples.join(", ")
        ),
    }
}
