use crate::Error;
use crate::message::{Request, Response, ResponseError};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const JSONRPC_VERSION: &str = "2.0";
const RESPONSE_CAPACITY: usize = 64;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const PARSE_ERROR: i64 = -32700;
const METHOD_NOT_FOUND: i64 = -32601;
const SERVER_ERROR: i64 = -32000;

pub async fn serve<F, Fut>(handler: F) -> Result<(), Error>
where
    F: Fn(String, Option<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<Result<Value, Error>>> + Send + 'static,
{
    let handler: Arc<F> = Arc::new(handler);
    let (sender, receiver) = mpsc::channel::<Response>(RESPONSE_CAPACITY);
    let writer: JoinHandle<Result<(), Error>> = tokio::spawn(write(receiver));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();

    while let Some(line) = lines.next_line().await? {
        let request: Request = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(err) => {
                let message: String = format!("Parse error: {}", err);
                send(&sender, failure(Value::Null, PARSE_ERROR, message)).await;

                continue;
            }
        };

        let handler: Arc<F> = Arc::clone(&handler);
        let sender: mpsc::Sender<Response> = sender.clone();
        tokio::spawn(async move {
            let response: Response = respond(handler, request).await;
            send(&sender, response).await;
        });
    }

    drop(sender);
    match tokio::time::timeout(SHUTDOWN_TIMEOUT, writer).await {
        Ok(written) => written??,
        Err(_) => log::warn!("Gave up waiting for in-flight requests"),
    }

    Ok(())
}

async fn respond<F, Fut>(handler: Arc<F>, request: Request) -> Response
where
    F: Fn(String, Option<Value>) -> Fut,
    Fut: Future<Output = Option<Result<Value, Error>>>,
{
    let method: String = request.method;
    match handler(method.clone(), request.params).await {
        Some(Ok(result)) => Response {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: request.id,
            result: Some(result),
            error: None,
        },
        Some(Err(err)) => failure(request.id, SERVER_ERROR, err.to_string()),
        None => failure(
            request.id,
            METHOD_NOT_FOUND,
            format!("Method not found: {}", method),
        ),
    }
}

fn failure(id: Value, code: i64, message: String) -> Response {
    Response {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id,
        result: None,
        error: Some(ResponseError { code, message }),
    }
}

async fn send(sender: &mpsc::Sender<Response>, response: Response) {
    match sender.send(response).await {
        Ok(_) => {}
        Err(err) => log::error!("Failed to queue response: {}", err),
    }
}

async fn write(mut receiver: mpsc::Receiver<Response>) -> Result<(), Error> {
    let mut stdout = tokio::io::stdout();
    while let Some(response) = receiver.recv().await {
        let mut line: Vec<u8> = serde_json::to_vec(&response)?;
        line.push(b'\n');
        stdout.write_all(&line).await?;
        stdout.flush().await?;
    }

    Ok(())
}
