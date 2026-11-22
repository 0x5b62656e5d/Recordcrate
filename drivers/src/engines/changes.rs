use crate::Error;
use crate::engines::Column;
use crate::params::Change;
use std::collections::HashMap;

pub struct Dialect {
    pub default: fn(&Column) -> String,
    pub default_values: &'static str,
    pub literal: fn(&str, &Column, bool) -> String,
    pub omits_defaults: bool,
    pub placeholder: fn(usize, &Column, bool) -> String,
    pub quote: fn(&str) -> String,
    pub target: fn(&Column, bool) -> String,
}

pub struct Write {
    pub checked: bool,
    pub parameters: Vec<Parameter>,
    pub preview: String,
    pub sql: String,
}

pub struct Parameter {
    pub column: usize,
    pub value: String,
}

impl Write {
    fn text(&mut self, text: &str) {
        self.sql.push_str(text);
        self.preview.push_str(text);
    }

    fn value(
        &mut self,
        index: usize,
        column: &Column,
        value: &Option<String>,
        typed: bool,
        dialect: &Dialect,
    ) {
        let value: &str = match value {
            Some(value) => value,
            None => return self.text("NULL"),
        };

        self.parameters.push(Parameter {
            column: index,
            value: value.to_string(),
        });
        self.sql
            .push_str(&(dialect.placeholder)(self.parameters.len(), column, typed));
        self.preview
            .push_str(&(dialect.literal)(value, column, typed));
    }

    fn filter(
        &mut self,
        columns: &[Column],
        primary_key: &[String],
        matched: &Option<HashMap<String, Option<String>>>,
        dialect: &Dialect,
    ) -> Result<(), Error> {
        let matched: &HashMap<String, Option<String>> = match matched {
            Some(matched) if !matched.is_empty() => matched,
            _ => return Err("Missing match".into()),
        };

        self.text(" WHERE ");
        let mut first: bool = true;
        for (index, column) in columns.iter().enumerate() {
            let value: &Option<String> = match matched.get(&column.name) {
                Some(value) => value,
                None => continue,
            };
            if !first {
                self.text(" AND ");
            }
            first = false;

            let typed: bool = primary_key.contains(&column.name);
            self.text(&(dialect.target)(column, typed));
            match value {
                Some(_) => {
                    self.text(" = ");
                    self.value(index, column, value, typed, dialect);
                }
                None => self.text(" IS NULL"),
            }
        }

        Ok(())
    }
}

pub fn plan(
    table: &str,
    columns: &[Column],
    primary_key: &[String],
    changes: &[Change],
    dialect: &Dialect,
) -> Result<Vec<Write>, Error> {
    changes
        .iter()
        .enumerate()
        .map(|(index, change)| {
            write(table, columns, primary_key, change, dialect)
                .map_err(|err| format!("Change {}: {}", index + 1, err).into())
        })
        .collect()
}

fn write(
    table: &str,
    columns: &[Column],
    primary_key: &[String],
    change: &Change,
    dialect: &Dialect,
) -> Result<Write, Error> {
    let matched = change.r#match.iter().flat_map(|matched| matched.keys());
    for name in change.values.keys().chain(&change.defaults).chain(matched) {
        if !columns.iter().any(|column| &column.name == name) {
            return Err(format!("Unknown column: {}", name).into());
        }
    }
    if let Some(name) = change
        .defaults
        .iter()
        .find(|name| change.values.contains_key(*name))
    {
        return Err(format!("{} has both a value and a default", name).into());
    }

    let mut write: Write = Write {
        checked: true,
        parameters: Vec::new(),
        preview: String::new(),
        sql: String::new(),
    };
    match change.op.as_str() {
        "update" => {
            write.text(&format!("UPDATE {} SET ", table));
            let mut assigned: usize = 0;
            for (index, column) in columns.iter().enumerate() {
                let value: Option<&Option<String>> = change.values.get(&column.name);
                let reset: bool = change.defaults.contains(&column.name);
                if value.is_none() && !reset {
                    continue;
                }
                if assigned > 0 {
                    write.text(", ");
                }
                assigned += 1;

                write.text(&format!("{} = ", (dialect.quote)(&column.name)));
                match value {
                    Some(value) => write.value(index, column, value, true, dialect),
                    None => write.text(&(dialect.default)(column)),
                }
            }
            if assigned == 0 {
                return Err("Nothing to update".into());
            }
            write.filter(columns, primary_key, &change.r#match, dialect)?;
        }
        "insert" => {
            write.checked = false;
            let chosen: Vec<(usize, &Column)> = columns
                .iter()
                .enumerate()
                .filter(|(_, column)| {
                    change.values.contains_key(&column.name)
                        || (!dialect.omits_defaults && change.defaults.contains(&column.name))
                })
                .collect();
            if chosen.is_empty() {
                write.text(&format!("INSERT INTO {} {}", table, dialect.default_values));

                return Ok(write);
            }

            let names: Vec<String> = chosen
                .iter()
                .map(|(_, column)| (dialect.quote)(&column.name))
                .collect();
            write.text(&format!(
                "INSERT INTO {} ({}) VALUES (",
                table,
                names.join(", ")
            ));
            for (position, (index, column)) in chosen.into_iter().enumerate() {
                if position > 0 {
                    write.text(", ");
                }
                match change.values.get(&column.name) {
                    Some(value) => write.value(index, column, value, true, dialect),
                    None => write.text(&(dialect.default)(column)),
                }
            }
            write.text(")");
        }
        "delete" => {
            write.text(&format!("DELETE FROM {}", table));
            write.filter(columns, primary_key, &change.r#match, dialect)?;
        }
        op => return Err(format!("Unknown op: {}", op).into()),
    }

    Ok(write)
}
