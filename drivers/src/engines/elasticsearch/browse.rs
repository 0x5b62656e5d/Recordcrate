use super::mapping::{self, Field, Mapping};
use super::responses;
use super::{Flavor, Http, Session, segment};
use crate::Error;
use crate::engines::{Column, Editing, Page, Total, required};
use crate::params::{Browse, Sort};
use reqwest::Method;
use serde_json::{Map, Value, json};

pub const ID: &str = "_id";
const DEFAULT_WINDOW: u64 = 10_000;
const KEEP_ALIVE: &str = "5m";
const NEW_ID: &str = "generated";
const PIT_PREFIX: &str = "pit:";
const TOO_LARGE: &str = "Result window is too large";
const UNMAPPED: &str = "unmapped";

type Fetched = (Vec<Value>, Option<Total>, Option<Position>);

#[derive(Debug, PartialEq)]
pub enum Paging {
    Deep,
    Plain { from: u64, size: u64 },
}

#[derive(Clone, Copy)]
struct Search<'a> {
    flavor: Flavor,
    http: &'a Http,
    object: &'a str,
    query: &'a Value,
    sort: &'a [Value],
}

pub enum Position {
    After {
        after: Vec<Value>,
        offset: u64,
        pit: String,
    },
    Offset(u64),
}

pub async fn browse(session: &Session, params: &Browse) -> Result<Page, Error> {
    let object: &str = required(&params.object, "object")?;
    let http: Http = session.http();
    let mapping: Mapping = load(&http, object).await?;
    let editable: bool = mapping.is_index(object);
    let query: Value = filter(&params.filter)?;
    let sort: Vec<Value> = sorting(&params.sort, &mapping)?;
    let limit: u64 = u64::from(params.limit);
    let position: Position = position(&params.page)?;
    let search: Search<'_> = Search {
        flavor: session.flavor,
        http: &http,
        object,
        query: &query,
        sort: &sort,
    };

    let (hits, total, next): Fetched = match position {
        Position::Offset(offset) => {
            let mut window: u64 = match offset + limit > DEFAULT_WINDOW {
                true => window(&http, object).await?,
                false => DEFAULT_WINDOW,
            };
            let mut fetched: Result<Fetched, Error> = page(&search, offset, limit, window).await;
            let narrower: bool = match &fetched {
                Err(err) => window == DEFAULT_WINDOW && err.to_string().contains(TOO_LARGE),
                Ok(_) => false,
            };
            if narrower {
                window = self::window(&http, object).await?;
                fetched = page(&search, offset, limit, window).await;
            }

            fetched?
        }
        Position::After { after, offset, pit } => {
            let start: Option<(String, Vec<Value>)> = Some((pit, after));
            let fetched: Result<Fetched, Error> = deep(&search, offset, limit, start.clone()).await;
            match fetched {
                Err(err) if err.to_string().contains(TOO_LARGE) => {
                    let size: u64 = limit.min(window(&http, object).await?);

                    deep(&search, offset, size, start).await?
                }
                fetched => fetched?,
            }
        }
    };

    let mut columns: Vec<Column> = vec![Column {
        editing: editable.then(|| Editing {
            default: Some(NEW_ID.to_string()),
            nullable: false,
            references: None,
            values: None,
        }),
        kind: "text".to_string(),
        name: ID.to_string(),
        r#type: ID.to_string(),
    }];
    columns.extend(mapping.fields.iter().map(|field| column(field, editable)));
    let mut extra: Vec<String> = Vec::new();
    for hit in &hits {
        for key in hit["_source"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
        {
            if !mapping.covers(key) && !extra.contains(key) {
                extra.push(key.clone());
            }
        }
    }
    for name in &extra {
        let values: Vec<Value> = hits
            .iter()
            .filter_map(|hit| hit["_source"].get(name.as_str()).cloned())
            .collect();
        let borrowed: Vec<&Value> = values.iter().collect();
        let (_, kind): (String, &str) = responses::inferred(&borrowed);
        columns.push(Column {
            editing: editable.then_some(Editing {
                default: None,
                nullable: true,
                references: None,
                values: None,
            }),
            kind: kind.to_string(),
            name: name.clone(),
            r#type: UNMAPPED.to_string(),
        });
    }

    let rows: Vec<Vec<Option<String>>> = hits
        .iter()
        .map(|hit| {
            columns
                .iter()
                .map(|column| match column.name.as_str() {
                    ID => mapping::cell(&hit["_id"]),
                    name => mapping::lookup(&hit["_source"], name)
                        .as_ref()
                        .and_then(mapping::cell),
                })
                .collect()
        })
        .collect();

    Ok(Page {
        columns,
        next_page: next.map(|next| token(&next)),
        primary_key: match editable {
            true => vec![ID.to_string()],
            false => Vec::new(),
        },
        rows,
        total,
    })
}

async fn page(search: &Search<'_>, offset: u64, limit: u64, window: u64) -> Result<Fetched, Error> {
    let Search {
        http,
        object,
        query,
        sort,
        ..
    } = *search;
    let (from, size): (u64, u64) = match paging(offset, limit, window) {
        Paging::Plain { from, size } => (from, size),
        Paging::Deep => {
            return deep(search, offset, limit.min(window), None).await;
        }
    };
    let mut body: Value = json!({
        "query": query,
        "from": from,
        "size": size,
        "track_total_hits": true,
    });
    if !sort.is_empty() {
        body["sort"] = Value::Array(sort.to_vec());
    }
    let path: String = format!("/{}/_search", segment(object));
    let reply: Value = http.json(Method::POST, &path, Some(&body)).await?;
    let hits: Vec<Value> = listed(&reply);
    let total: Option<Total> = counted(&reply);
    let end: u64 = from + hits.len() as u64;
    let more: bool = hits.len() as u64 == limit
        && total
            .as_ref()
            .is_none_or(|total| !total.exact || (end as i64) < total.count);

    Ok((hits, total, more.then_some(Position::Offset(end))))
}

pub fn paging(offset: u64, limit: u64, window: u64) -> Paging {
    match offset + limit <= window {
        true => Paging::Plain {
            from: offset,
            size: limit,
        },
        false => Paging::Deep,
    }
}

async fn deep(
    search: &Search<'_>,
    offset: u64,
    limit: u64,
    start: Option<(String, Vec<Value>)>,
) -> Result<Fetched, Error> {
    let Search {
        flavor,
        http,
        object,
        query,
        sort,
    } = *search;
    let mut order: Vec<Value> = match sort.is_empty() {
        true => vec![json!({ "_score": "desc" })],
        false => sort.to_vec(),
    };
    order.push(json!({ "_shard_doc": "asc" }));

    let (mut pit, after): (String, Option<Vec<Value>>) = match start {
        Some((pit, after)) => (pit, Some(after)),
        None => {
            let path: String = match flavor {
                Flavor::Elasticsearch => {
                    format!("/{}/_pit?keep_alive={}", segment(object), KEEP_ALIVE)
                }
                Flavor::Opensearch => format!(
                    "/{}/_search/point_in_time?keep_alive={}",
                    segment(object),
                    KEEP_ALIVE
                ),
            };
            let opened: Value = http.json(Method::POST, &path, None).await?;
            let pit: String = opened["id"]
                .as_str()
                .or_else(|| opened["pit_id"].as_str())
                .ok_or("The server didn't open a point in time")?
                .to_string();
            let after: Option<Vec<Value>> = match offset {
                0 => None,
                offset => {
                    let body: Value = json!({
                        "query": query,
                        "sort": order,
                        "from": offset - 1,
                        "size": 1,
                        "pit": { "id": pit, "keep_alive": KEEP_ALIVE },
                    });
                    let reply: Value = http.json(Method::POST, "/_search", Some(&body)).await?;
                    listed(&reply)
                        .last()
                        .and_then(|hit| hit["sort"].as_array().cloned())
                }
            };

            (pit, after)
        }
    };

    let mut body: Value = json!({
        "query": query,
        "sort": order,
        "size": limit,
        "track_total_hits": true,
        "pit": { "id": pit, "keep_alive": KEEP_ALIVE },
    });
    if let Some(after) = after {
        body["search_after"] = Value::Array(after);
    }
    let reply: Value = http
        .json(Method::POST, "/_search", Some(&body))
        .await
        .map_err(expired)?;
    if let Some(renewed) = reply["pit_id"].as_str() {
        pit = renewed.to_string();
    }
    let hits: Vec<Value> = listed(&reply);
    let total: Option<Total> = counted(&reply);
    let end: u64 = offset + hits.len() as u64;
    let last: Option<Vec<Value>> = hits.last().and_then(|hit| hit["sort"].as_array().cloned());
    let more: bool = hits.len() as u64 == limit
        && total
            .as_ref()
            .is_none_or(|total| !total.exact || (end as i64) < total.count);
    let next: Option<Position> = match (more, last) {
        (true, Some(after)) => Some(Position::After {
            after,
            offset: end,
            pit,
        }),
        _ => {
            close(flavor, http, &pit).await;

            None
        }
    };

    Ok((hits, total, next))
}

async fn close(flavor: Flavor, http: &Http, pit: &str) {
    let (path, body): (&str, Value) = match flavor {
        Flavor::Elasticsearch => ("/_pit", json!({ "id": pit })),
        Flavor::Opensearch => ("/_search/point_in_time", json!({ "pit_id": [pit] })),
    };
    if let Err(err) = http.json(Method::DELETE, path, Some(&body)).await {
        log::warn!("Could not close a point in time: {}", err);
    }
}

fn expired(err: Error) -> Error {
    if err.to_string().contains("search_context_missing_exception") {
        return "The snapshot this page was read from expired after 5 minutes without use; go back to the first page".into();
    }

    err
}

async fn window(http: &Http, object: &str) -> Result<u64, Error> {
    let path: String = format!(
        "/{}/_settings/index.max_result_window?include_defaults=true&flat_settings=true",
        segment(object)
    );
    let settings: Value = http.json(Method::GET, &path, None).await?;
    let smallest: Option<u64> = settings
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, index)| {
            let setting: &Value = match &index["settings"]["index.max_result_window"] {
                Value::Null => &index["defaults"]["index.max_result_window"],
                setting => setting,
            };

            match setting {
                Value::String(text) => text.parse::<u64>().ok(),
                setting => setting.as_u64(),
            }
        })
        .min();

    Ok(smallest.unwrap_or(DEFAULT_WINDOW))
}

pub async fn load(http: &Http, object: &str) -> Result<Mapping, Error> {
    let path: String = format!("/{}/_mapping", segment(object));
    let body: Value = http.json(Method::GET, &path, None).await?;

    Ok(mapping::parse(&body))
}

pub fn filter(filter: &Option<String>) -> Result<Value, Error> {
    let text: &str = match filter.as_deref().map(str::trim) {
        Some(text) if !text.is_empty() => text,
        _ => return Ok(json!({ "match_all": {} })),
    };
    if !text.starts_with('{') {
        return Ok(json!({ "query_string": { "query": text } }));
    }

    let parsed: Value = serde_json::from_str(text)
        .map_err(|err| format!("The filter isn't valid JSON: {}", err))?;
    let object: &Map<String, Value> = parsed
        .as_object()
        .ok_or("The filter must be a JSON object")?;
    match (object.len(), object.get("query")) {
        (1, Some(query)) => Ok(query.clone()),
        _ => Ok(parsed),
    }
}

pub fn sorting(sort: &Option<Vec<Sort>>, mapping: &Mapping) -> Result<Vec<Value>, Error> {
    let mut order: Vec<Value> = Vec::new();
    for item in sort.iter().flatten() {
        let direction: &str = if item.descending { "desc" } else { "asc" };
        let path: String = match (item.column.as_str(), mapping.field(&item.column)) {
            (ID, _) => ID.to_string(),
            (_, Some(field)) => match &field.sort {
                Some(path) => path.clone(),
                None => {
                    return Err(format!(
                        "{} is a {} field without a keyword sub-field, so it can't be sorted",
                        field.name, field.r#type
                    )
                    .into());
                }
            },
            (name, None) => return Err(format!("Unknown sort column: {}", name).into()),
        };
        order.push(json!({ path: { "order": direction } }));
    }

    Ok(order)
}

pub fn position(page: &Option<String>) -> Result<Position, Error> {
    let page: &str = match page {
        Some(page) => page,
        None => return Ok(Position::Offset(0)),
    };
    let invalid = || -> Error { format!("Invalid page: {}", page).into() };
    if let Some(state) = page.strip_prefix(PIT_PREFIX) {
        let state: Value = serde_json::from_str(state).map_err(|_| invalid())?;

        return Ok(Position::After {
            after: state["after"].as_array().cloned().ok_or_else(invalid)?,
            offset: state["offset"].as_u64().ok_or_else(invalid)?,
            pit: state["pit"].as_str().ok_or_else(invalid)?.to_string(),
        });
    }

    page.parse::<u64>()
        .map(Position::Offset)
        .map_err(|_| invalid())
}

pub fn token(position: &Position) -> String {
    match position {
        Position::Offset(offset) => offset.to_string(),
        Position::After { after, offset, pit } => format!(
            "{}{}",
            PIT_PREFIX,
            json!({ "after": after, "offset": offset, "pit": pit })
        ),
    }
}

fn column(field: &Field, editable: bool) -> Column {
    Column {
        editing: editable.then_some(Editing {
            default: None,
            nullable: true,
            references: None,
            values: None,
        }),
        kind: mapping::kind(&field.r#type).to_string(),
        name: field.name.clone(),
        r#type: field.r#type.clone(),
    }
}

fn listed(reply: &Value) -> Vec<Value> {
    reply["hits"]["hits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn counted(reply: &Value) -> Option<Total> {
    let total: &Value = &reply["hits"]["total"];
    let count: i64 = total["value"].as_i64().or_else(|| total.as_i64())?;

    Some(Total {
        count,
        exact: total["relation"]
            .as_str()
            .is_none_or(|relation| relation == "eq"),
    })
}
