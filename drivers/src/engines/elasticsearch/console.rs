use crate::Error;
use reqwest::{Method, Url};
use serde_json::Value;

const BASE: &str = "http://console.invalid";
const METHODS: [&str; 6] = ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"];
const NDJSON_ENDPOINTS: [&str; 2] = ["_bulk", "_msearch"];
const READ_POSTS: [&str; 5] = ["_count", "_mget", "_msearch", "_search", "_sql"];
const TRIPLE_QUOTE: &str = "\"\"\"";
const UNKNOWN_METHOD: &str = "Start the request with GET, POST, PUT, DELETE, HEAD or PATCH";
const MISSING_PATH: &str = "A request starts with a method and a path, such as GET /_search";

pub struct Request {
    pub body: Option<Payload>,
    pub method: Method,
    pub path: String,
}

pub struct Payload {
    pub bytes: Vec<u8>,
    pub ndjson: bool,
}

pub fn parse(statement: &str) -> Result<Request, Error> {
    let lines: Vec<&str> = uncommented(statement);
    let start: usize = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .ok_or(MISSING_PATH)?;
    let head: &str = lines[start].trim();
    let (word, path): (&str, &str) = match head.split_once(char::is_whitespace) {
        Some((word, path)) if !path.trim().is_empty() => (word, path.trim()),
        _ => return Err(MISSING_PATH.into()),
    };
    let upper: String = word.to_ascii_uppercase();
    if !METHODS.contains(&upper.as_str()) {
        return Err(UNKNOWN_METHOD.into());
    }

    let method: Method = Method::from_bytes(upper.as_bytes())?;
    let path: String = normalized(path);
    let text: String = quoted(&lines[start + 1..].join("\n"))?;
    let mut documents: Vec<Value> = Vec::new();
    for document in serde_json::Deserializer::from_str(&text).into_iter::<Value>() {
        documents.push(document.map_err(|err| format!("The body isn't valid JSON: {}", err))?);
    }
    let ndjson: bool = segments(&path)
        .iter()
        .any(|segment| NDJSON_ENDPOINTS.contains(&segment.as_str()));
    if documents.len() > 1 && !ndjson {
        return Err("Only _bulk and _msearch take more than one JSON document".into());
    }

    let body: Option<Payload> = match (documents.is_empty(), ndjson) {
        (true, _) => None,
        (false, true) => Some(Payload {
            bytes: lines_of(&documents).into_bytes(),
            ndjson: true,
        }),
        (false, false) => Some(Payload {
            bytes: serde_json::to_vec(&documents[0])?,
            ndjson: false,
        }),
    };

    Ok(Request { body, method, path })
}

pub fn reads(request: &Request) -> bool {
    if request.method == Method::GET || request.method == Method::HEAD {
        return true;
    }

    request.method == Method::POST
        && segments(&request.path)
            .last()
            .is_some_and(|segment| READ_POSTS.contains(&segment.as_str()))
}

pub fn segments(path: &str) -> Vec<String> {
    let url: Url = match Url::parse(BASE).and_then(|base| base.join(path)) {
        Ok(url) => url,
        Err(_) => return Vec::new(),
    };

    url.path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn lines_of(documents: &[Value]) -> String {
    documents
        .iter()
        .map(|document| format!("{}\n", document))
        .collect()
}

pub fn text(method: &str, path: &str, body: Option<&Value>) -> String {
    match body {
        Some(body) => format!(
            "{} {}\n{}",
            method,
            path,
            serde_json::to_string_pretty(body).unwrap_or_default()
        ),
        None => format!("{} {}", method, path),
    }
}

fn normalized(path: &str) -> String {
    let path: String = match path.starts_with('/') {
        true => path.to_string(),
        false => format!("/{}", path),
    };
    let cat: bool = segments(&path).first().is_some_and(|first| first == "_cat");
    let formatted: bool = path
        .split_once('?')
        .is_some_and(|(_, query)| query.split('&').any(|pair| pair.starts_with("format=")));
    if !cat || formatted {
        return path;
    }

    // Recordcrate shows the cat APIs as tables, which needs their JSON form.
    match path.contains('?') {
        true => format!("{}&format=json", path),
        false => format!("{}?format=json", path),
    }
}

fn uncommented(statement: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = Vec::new();
    let mut open: bool = false;
    for line in statement.lines() {
        let trimmed: &str = line.trim_start();
        if !open && (trimmed.starts_with('#') || trimmed.starts_with("//")) {
            continue;
        }
        if line.matches(TRIPLE_QUOTE).count() % 2 == 1 {
            open = !open;
        }
        lines.push(line);
    }

    lines
}

fn quoted(body: &str) -> Result<String, Error> {
    let mut out: String = String::new();
    let mut rest: &str = body;
    while let Some(start) = rest.find(TRIPLE_QUOTE) {
        out.push_str(&rest[..start]);
        let inside: &str = &rest[start + TRIPLE_QUOTE.len()..];
        let end: usize = inside
            .find(TRIPLE_QUOTE)
            .ok_or("A \"\"\" string isn't closed")?;
        out.push_str(&serde_json::to_string(&inside[..end])?);
        rest = &inside[end + TRIPLE_QUOTE.len()..];
    }
    out.push_str(rest);

    Ok(out)
}
