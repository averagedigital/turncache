use crate::{Args, ui::Ui};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::time::Duration;

pub fn validate(url: &Url) -> Result<bool> {
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (local && url.scheme() == "http"),
        "use HTTPS or localhost"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "credentials and query strings are prohibited in endpoint URLs"
    );
    Ok(local)
}

fn final_message(value: &Value) -> Result<String> {
    ensure!(value["status"] == "completed", "incomplete response");
    let mut messages = value["output"]
        .as_array()
        .context("missing output")?
        .iter()
        .filter(|v| v["type"] == "message" && v["phase"] != "commentary");
    let msg = messages.next().context("no final message")?;
    ensure!(messages.next().is_none(), "ambiguous final messages");
    let parts = msg["content"].as_array().context("missing content")?;
    ensure!(
        parts.len() == 1 && parts[0]["type"] == "output_text",
        "expected one text answer"
    );
    Ok(parts[0]["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("missing answer")?
        .into())
}

fn check_limit(error: &Value) -> Result<()> {
    match error["code"].as_str() {
        Some("subscription_sharing_usage_limit_exceeded") => {
            bail!("ChatGPT plan usage limit reached")
        }
        Some("subscription_sharing_usage_unavailable") => bail!("ChatGPT plan usage unavailable"),
        _ => Ok(()),
    }
}

#[derive(Default)]
struct Stream {
    content: String,
    usage: Value,
    done: bool,
    responses: bool,
    buffer: Vec<u8>,
}
impl Stream {
    fn push(&mut self, bytes: &[u8]) -> Result<()> {
        self.buffer.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(pos) = self.buffer[start..].iter().position(|b| *b == b'\n') {
            let end = start + pos;
            let line = std::str::from_utf8(&self.buffer[start..end])?.trim();
            start = end + 1;
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                ensure!(!self.responses, "missing response.completed");
                self.done = true;
                break;
            }
            let item: Value = serde_json::from_str(data)?;
            check_limit(&item["response"]["error"])?;
            check_limit(&item["error"])?;
            ensure!(
                item.get("error").is_none_or(Value::is_null),
                "provider returned a stream error"
            );
            if let Some(kind) = item["type"].as_str() {
                self.responses = true;
                match kind {
                    "response.output_text.delta" => self
                        .content
                        .push_str(item["delta"].as_str().context("missing delta")?),
                    "response.completed" => {
                        ensure!(
                            item["response"]["status"] == "completed",
                            "incomplete response"
                        );
                        self.content.clear();
                        if item["response"].get("output").is_some() {
                            self.content = final_message(&item["response"])?;
                        }
                        self.usage = item["response"]["usage"].clone();
                        self.done = true;
                        break;
                    }
                    "response.failed"
                    | "response.incomplete"
                    | "response.refusal.delta"
                    | "error" => bail!("provider stopped: {kind}"),
                    _ => {}
                }
            } else if let Some(s) = item["choices"][0]["delta"]["content"].as_str() {
                self.content.push_str(s);
            }
            if item["usage"].is_object() {
                self.usage = item["usage"].clone();
            }
            ensure!(
                self.content.len() <= 4 * 1024 * 1024,
                "model reply too large"
            );
        }
        self.buffer.drain(..start);
        ensure!(
            self.buffer.len() < 4 * 1024 * 1024,
            "stream frame too large"
        );
        Ok(())
    }
}

pub async fn request(
    client: &Client,
    args: &Args,
    system: &str,
    prompt: &str,
    ui: &mut Ui,
    started: &mut Option<std::time::Instant>,
) -> Result<(String, Value)> {
    use crate::Provider;
    if args.provider == Some(Provider::Claude) {
        return crate::claude::request(args.model.as_deref(), system, prompt, ui, started);
    }
    let plan = args.provider == Some(Provider::Chatgpt);
    let local = validate(&args.endpoint)?;
    let model = args.model.as_ref().context("set /model NAME first")?;
    let responses = plan
        || !args
            .endpoint
            .path()
            .trim_end_matches('/')
            .ends_with("/chat/completions");
    let streaming = ui.interactive || plan;
    let body = if responses {
        json!({"model":model,"instructions":system,"input":[{"role":"user","content":prompt}],"store":false,"stream":streaming})
    } else {
        let mut b = json!({"model":model,"messages":[{"role":"system","content":system},{"role":"user","content":prompt}],"stream":streaming});
        if streaming {
            b["stream_options"] = json!({"include_usage":true});
        }
        b
    };
    let mut req = if plan {
        client
            .post("https://api.openai.com/v1/responses")
            .bearer_auth(crate::auth::access(client).await?)
    } else {
        let mut r = client.post(args.endpoint.clone());
        if !local && let Ok(key) = std::env::var("TURNCACHE_API_KEY") {
            r = r.bearer_auth(key);
        }
        r
    };
    req = req.json(&body);
    let mut stream = Stream {
        responses,
        ..Default::default()
    };
    let mut last = 0;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let work = async {
        *started = Some(std::time::Instant::now());
        let mut response = req.send().await?;
        if plan && let Err(e) = response.error_for_status_ref() {
            if let Ok(v) = response.json::<Value>().await {
                check_limit(&v["error"])?;
            }
            return Err(e.into());
        }
        response.error_for_status_ref()?;
        if plan
            || response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.starts_with("text/event-stream"))
        {
            while let Some(bytes) = response.chunk().await? {
                if tx.send(bytes.to_vec()).await.is_err() {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(None)
        } else {
            let value: Value = response.json().await?;
            if responses {
                let text = final_message(&value)?;
                return Ok(Some((text, value["usage"].clone())));
            }
            let text = value["choices"][0]["message"]["content"]
                .as_str()
                .context("missing model content")?;
            Ok(Some((text.to_owned(), value["usage"].clone())))
        }
    };
    tokio::pin!(work);
    let mut tick = tokio::time::interval(Duration::from_millis(32));
    loop {
        tokio::select! {
            result=&mut work=>{
                if let Some(v)=result?{return Ok(v)}
                while let Ok(bytes)=rx.try_recv(){stream.push(&bytes)?;}
                if !stream.done {bail!("incomplete response stream")}
                break
            }
            Some(bytes)=rx.recv()=>{
                stream.push(&bytes)?;
                if stream.done{break}
            }
            _=tick.tick()=>{
                if last!=stream.content.len(){
                    last=stream.content.len();
                    ui.stream=stream.content.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
                    ui.redraw()?;
                }
                ui.tick(Duration::ZERO)?;
            }
        }
    }
    ensure!(!stream.content.is_empty(), "no final answer");
    Ok((stream.content, stream.usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_unicode_and_usage() {
        let mut s = Stream::default();
        for b in "data: {\"choices\":[{\"delta\":{\"content\":\"answer Я\"}}]}\r\n\r\ndata: {\"usage\":{\"prompt_tokens\":3}}\n\ndata: [DONE]\n\n".as_bytes(){
            s.push(&[*b]).unwrap();
        }
        assert!(s.done);
        assert_eq!(s.content, "answer Я");
        assert_eq!(s.usage["prompt_tokens"], 3);
    }
}

#[test]
fn responses_events_require_completion() {
    let mut stream = Stream::default();
    stream
        .push(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"answer ok\"}\n")
        .unwrap();
    assert_eq!(stream.content, "answer ok");
    assert!(!stream.done);
    assert!(
        stream
            .push(b"data: {\"type\":\"response.incomplete\"}\n")
            .is_err()
    );
    let mut completed = Stream::default();
    completed.push(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":9}}}\n").unwrap();
    assert!(completed.done);
    assert_eq!(completed.usage["input_tokens"], 9);
}

#[test]
fn responses_rejects_early_done_marker() {
    let mut s = Stream::default();
    s.push(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"touch file\"}\n")
        .unwrap();
    assert!(s.push(b"data: [DONE]\n").is_err());
}

#[test]
fn completed_response_selects_only_final_message() {
    let mut stream = Stream::default();
    let msg = serde_json::json!({"type":"message","content":[{"type":"output_text","text":"answer apple"}]});
    let mut comment = msg.clone();
    comment["phase"] = json!("commentary");
    let mut event = json!({"type":"response.completed","response":{"status":"completed","output":[comment,msg]}});
    stream
        .push(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"just thinking\"}\n")
        .unwrap();
    stream.push(format!("data: {event}\n").as_bytes()).unwrap();
    assert_eq!(stream.content, "answer apple");
    event["response"]["output"] = json!([msg, msg]);
    assert!(
        Stream::default()
            .push(format!("data: {event}\n").as_bytes())
            .is_err()
    );
}
