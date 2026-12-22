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

#[derive(Default)]
struct Stream {
    content: String,
    usage: Value,
    done: bool,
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
                self.done = true;
                break;
            }
            let item: Value = serde_json::from_str(data)?;
            ensure!(
                item.get("error").is_none(),
                "provider returned a stream error"
            );
            if let Some(s) = item["choices"][0]["delta"]["content"].as_str() {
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
) -> Result<(String, Value)> {
    let local = validate(&args.endpoint)?;
    let model = args.model.as_ref().context("set /model NAME first")?;
    let mut body = json!({"model":model,"messages":[{"role":"system","content":system},{"role":"user","content":prompt}],"stream":ui.interactive});
    if ui.interactive {
        body["stream_options"] = json!({"include_usage":true});
    }
    let mut req = client.post(args.endpoint.clone()).json(&body);
    if !local && let Ok(key) = std::env::var("TURNCACHE_API_KEY") {
        req = req.bearer_auth(key);
    }
    let mut stream = Stream::default();
    let mut last = 0;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let work = async {
        let mut response = req.send().await?.error_for_status()?;
        if response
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
