use crate::Error;
use reqwest::Response;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

pub const FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";
const EXCEPTION_MARKER: &[u8] = b"__exception__";
const FORMAT_CLAUSE: &str = "Recordcrate reads ClickHouse results as JSONCompactEachRowWithNamesAndTypes; remove the FORMAT clause";
const MAX_ERROR_BYTES: usize = 1 << 20;
const MAX_ERROR_LINES: usize = 20;
const STACK_TRACE: &str = "Stack trace:";
const VERSION_SUFFIX: &str = " (version ";

pub struct Reader {
    pub written: Option<u64>,
    buffer: Vec<u8>,
    done: bool,
    failed: Option<String>,
    matches: bool,
    response: Response,
}

pub struct Header {
    pub names: Vec<String>,
    pub types: Vec<String>,
}

impl Reader {
    pub fn new(response: Response) -> Reader {
        let header = |name: &str| -> Option<String> {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let matches: bool = header("X-ClickHouse-Format").is_none_or(|format| format == FORMAT);
        let written: Option<u64> = header("X-ClickHouse-Summary")
            .and_then(|summary| serde_json::from_str::<Value>(&summary).ok())
            .and_then(|summary| match &summary["written_rows"] {
                Value::String(rows) => rows.parse::<u64>().ok(),
                rows => rows.as_u64(),
            });

        Reader {
            written,
            buffer: Vec::new(),
            done: false,
            failed: None,
            matches,
            response,
        }
    }

    pub async fn header(&mut self) -> Result<Option<Header>, Error> {
        let names: Vec<u8> = match self.line().await? {
            Some(line) => line,
            None => return Ok(None),
        };
        if !self.matches {
            return Err(FORMAT_CLAUSE.into());
        }

        let types: Vec<u8> = match self.line().await? {
            Some(line) => line,
            None => return Err("ClickHouse sent column names without types".into()),
        };

        Ok(Some(Header {
            names: parse(&names)?,
            types: parse(&types)?,
        }))
    }

    pub async fn row(&mut self) -> Result<Option<Vec<Option<String>>>, Error> {
        let line: Vec<u8> = match self.line().await? {
            Some(line) => line,
            None => return Ok(None),
        };
        let values: Vec<&RawValue> = parse(&line)?;

        Ok(Some(values.into_iter().map(render).collect()))
    }

    pub async fn rows(&mut self) -> Result<Vec<Vec<Option<String>>>, Error> {
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        if self.header().await?.is_none() {
            return Ok(rows);
        }
        while let Some(row) = self.row().await? {
            rows.push(row);
        }

        Ok(rows)
    }

    async fn line(&mut self) -> Result<Option<Vec<u8>>, Error> {
        loop {
            let end: Option<usize> = self.buffer.iter().position(|byte| *byte == b'\n');
            let mut line: Vec<u8> = match (end, self.done) {
                (Some(end), _) => self.buffer.drain(..=end).collect(),
                (None, true) if self.buffer.is_empty() => {
                    return match self.failed.take() {
                        Some(failed) => Err(failed.into()),
                        None => Ok(None),
                    };
                }
                (None, true) => std::mem::take(&mut self.buffer),
                (None, false) => {
                    self.fill().await;

                    continue;
                }
            };
            while line
                .last()
                .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
            {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            if line == EXCEPTION_MARKER {
                return Err(self.framed().await);
            }
            if line.starts_with(b"Code: ") {
                let rest: String = self.rest().await;

                return Err(clean(&format!("{}\n{}", String::from_utf8_lossy(&line), rest)).into());
            }

            return Ok(Some(line));
        }
    }

    async fn fill(&mut self) {
        match self.response.chunk().await {
            Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
            Ok(None) => self.done = true,
            Err(err) => {
                self.failed = Some(format!(
                    "ClickHouse stopped sending results: {}",
                    transport(err)
                ));
                self.done = true;
            }
        }
    }

    async fn rest(&mut self) -> String {
        while !self.done && self.buffer.len() < MAX_ERROR_BYTES {
            self.fill().await;
        }

        String::from_utf8_lossy(&std::mem::take(&mut self.buffer)).into_owned()
    }

    async fn framed(&mut self) -> Error {
        let rest: String = self.rest().await;
        let mut lines: Vec<&str> = rest
            .lines()
            .map(|line| line.trim_end_matches('\r'))
            .collect();
        let tag: String = if lines.is_empty() {
            String::new()
        } else {
            lines.remove(0).to_string()
        };
        while lines
            .last()
            .is_some_and(|line| line.is_empty() || line.as_bytes() == EXCEPTION_MARKER)
        {
            lines.pop();
        }
        if !tag.is_empty() && lines.last().is_some_and(|line| line.ends_with(&tag)) {
            lines.pop();
        }

        clean(&lines.join("\n")).into()
    }
}

pub async fn failure(response: Response) -> Error {
    let status: String = response.status().to_string();
    let mut reader: Reader = Reader::new(response);
    let mut body: Vec<String> = Vec::new();
    loop {
        match reader.line().await {
            Ok(Some(line)) if body.len() < MAX_ERROR_LINES => {
                body.push(String::from_utf8_lossy(&line).into_owned())
            }
            Ok(Some(_)) => {}
            Ok(None) if body.is_empty() => return format!("ClickHouse answered {}", status).into(),
            Ok(None) => return clean(&body.join("\n")).into(),
            Err(err) => return err,
        }
    }
}

pub fn clean(text: &str) -> String {
    let mut message: &str = text.trim();
    if let Some(index) = message.find(STACK_TRACE) {
        message = &message[..index];
    }
    if let Some(index) = message.rfind(VERSION_SUFFIX) {
        message = &message[..index];
    }

    message.trim().to_string()
}

pub fn transport(err: reqwest::Error) -> Error {
    let err: reqwest::Error = err.without_url();
    let mut message: String = err.to_string();
    let mut source: Option<&dyn std::error::Error> = std::error::Error::source(&err);
    while let Some(cause) = source {
        let text: String = cause.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }

    message.into()
}

pub fn render(value: &RawValue) -> Option<String> {
    let text: &str = value.get();
    match text.as_bytes().first() {
        Some(b'"') => {
            Some(serde_json::from_str::<String>(text).unwrap_or_else(|_| text.to_string()))
        }
        Some(b'n') => None,
        _ => Some(text.to_string()),
    }
}

fn parse<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, Error> {
    serde_json::from_slice(line)
        .map_err(|err| format!("Unreadable result from ClickHouse: {}", err).into())
}
