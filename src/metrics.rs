use crate::{Args, Provider, saved};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs::{DirBuilder, File},
    io::Write,
    os::unix::fs::DirBuilderExt,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub const BUILD: &str = match option_env!("TURNCACHE_BUILD") {
    Some(v) => v,
    None => "unversioned",
};

#[derive(Default, Serialize)]
struct Tokens {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cached_tokens: Option<u64>,
}

impl Tokens {
    fn read(v: &Value, claude: bool) -> Self {
        let mut input = v["input_tokens"]
            .as_u64()
            .or_else(|| v["prompt_tokens"].as_u64());
        let cached = if claude {
            let read = v["cache_read_input_tokens"].as_u64();
            let written = v["cache_creation_input_tokens"].as_u64();
            input = input
                .and_then(|n| n.checked_add(read.unwrap_or(0)))
                .and_then(|n| n.checked_add(written.unwrap_or(0)));
            read
        } else {
            v["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| v["prompt_tokens_details"]["cached_tokens"].as_u64())
        };
        Self {
            input_tokens: input,
            output_tokens: v["output_tokens"]
                .as_u64()
                .or_else(|| v["completion_tokens"].as_u64()),
            cached_tokens: cached,
        }
    }
    fn add(&mut self, next: &Self) {
        let sum = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
        self.input_tokens = sum(self.input_tokens, next.input_tokens);
        self.output_tokens = sum(self.output_tokens, next.output_tokens);
        self.cached_tokens = sum(self.cached_tokens, next.cached_tokens);
    }
    fn hit_rate(&self) -> Option<f64> {
        let input = self.input_tokens?;
        let cached = self.cached_tokens?;
        (input > 0 && cached <= input).then(|| cached as f64 / input as f64)
    }
}

#[derive(Default, Serialize)]
struct Totals {
    calls: u64,
    failed_calls: u64,
    missing_usage_calls: u64,
    model_ms: u128,
    context_bytes: usize,
    instruction_bytes: usize,
    shared_prefix_bytes: usize,
    #[serde(flatten)]
    tokens: Tokens,
    replays: u64,
    recalls: u64,
    workflow_updates: u64,
    commands: u64,
}

#[derive(Default)]
struct Prefix {
    system: String,
    prompt: String,
}
impl Prefix {
    fn observe(&mut self, system: String, prompt: String) -> usize {
        let shared = if self.system == system {
            system.len()
                + self
                    .prompt
                    .bytes()
                    .zip(prompt.bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
        } else {
            self.system
                .bytes()
                .zip(system.bytes())
                .take_while(|(a, b)| a == b)
                .count()
        };
        *self = Self { system, prompt };
        shared
    }
}

pub struct Metrics {
    previous: Prefix,
    destination: String,
    file: File,
    started: Instant,
    totals: Totals,
    ended: bool,
}

impl Metrics {
    pub fn start(full: bool, resumed: bool) -> Result<Self> {
        let dir = saved::root()?.join(".metrics");
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let (file, _) = tempfile::Builder::new()
            .prefix(&format!("{time}-"))
            .suffix(".jsonl")
            .tempfile_in(dir)?
            .keep()?;
        let mut m = Self {
            previous: Prefix::default(),
            destination: String::new(),
            file,
            started: Instant::now(),
            totals: Totals::default(),
            ended: false,
        };
        m.write(&json!({
            "event":"start", "schema":1, "version":env!("CARGO_PKG_VERSION"),
            "build":BUILD, "unix_ms":time, "full":full, "resumed":resumed
        }))?;
        Ok(m)
    }
    fn write(&mut self, v: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(v)?;
        bytes.push(b'\n');
        self.file.write_all(&bytes)?;
        Ok(())
    }
    pub fn call(
        &mut self,
        args: &Args,
        usage: Option<&Value>,
        system: String,
        prompt: String,
        ms: u128,
    ) -> Result<()> {
        let provider = match args.provider {
            Some(Provider::Claude) => "claude",
            Some(Provider::Chatgpt) => "chatgpt",
            None => "http",
        };
        let tokens = Tokens::read(
            usage.unwrap_or(&Value::Null),
            args.provider == Some(Provider::Claude),
        );
        let mut v = serde_json::to_value(&tokens)?;
        v["event"] = json!("call");
        let reported = usage.and_then(|v| v["reported_model"].as_str());
        v["model"] = json!(reported.or(args.model.as_deref()));
        v["autonomous"] = json!(args.autonomous);
        v["provider"] = json!(provider);
        v["ok"] = json!(usage.is_some());
        let bytes = prompt.len();
        let instructions = system.len();
        let destination = format!("{} {:?}", args.destination(), v["model"]);
        if self.destination != destination {
            self.previous = Prefix::default();
            self.destination = destination;
        }
        let shared = self.previous.observe(system, prompt);
        v["shared_prefix_bytes"] = json!(shared);
        v["instruction_bytes"] = json!(instructions);
        v["context_bytes"] = json!(bytes);
        v["model_ms"] = json!(ms);
        self.write(&v)?;
        let t = &mut self.totals;
        if tokens.input_tokens.is_none() || tokens.output_tokens.is_none() {
            t.missing_usage_calls += 1;
        } else if t.calls == t.missing_usage_calls {
            t.tokens = tokens;
        } else {
            t.tokens.add(&tokens);
        }
        t.calls += 1;
        t.failed_calls += u64::from(usage.is_none());
        t.context_bytes += bytes;
        t.shared_prefix_bytes += shared;
        t.instruction_bytes += instructions;
        t.model_ms += ms;
        Ok(())
    }
    pub fn display(&self, ui: &mut crate::ui::Ui) {
        let t = &self.totals;
        ui.set_usage(
            t.calls,
            t.tokens.input_tokens,
            t.tokens.output_tokens,
            t.tokens.hit_rate(),
        );
        if t.missing_usage_calls > 0 {
            ui.meter.push_str(&format!(
                "  ·  missing usage for {} calls",
                t.missing_usage_calls
            ));
            ui.usage_line.spans.push("   partial".into());
        }
    }
    pub fn command(&mut self) {
        self.totals.commands += 1;
    }
    pub fn replay(&mut self) {
        self.totals.replays += 1;
    }
    pub fn recall(&mut self) {
        self.totals.recalls += 1;
    }
    pub fn workflow_update(&mut self) {
        self.totals.workflow_updates += 1;
    }
    pub fn summary(&self) -> Result<Value> {
        let mut v = serde_json::to_value(&self.totals)?;
        v["wall_ms"] = json!(self.started.elapsed().as_millis());
        v["cache_hit_rate"] = json!(self.totals.tokens.hit_rate());
        v["version"] = json!(env!("CARGO_PKG_VERSION"));
        v["build"] = json!(BUILD);
        Ok(v)
    }
    pub fn end(&mut self, reason: &str) -> Result<()> {
        let mut v = self.summary()?;
        v["event"] = json!("end");
        v["reason"] = json!(reason);
        self.ended = true;
        self.write(&v)
    }
}
impl Drop for Metrics {
    fn drop(&mut self) {
        if !self.ended
            && let Err(e) = self.end("error")
        {
            eprintln!("metrics write failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_hit_rate_by_tokens_and_keeps_unknown_usage_missing() {
        let mut t = Tokens::read(
            &json!({"prompt_tokens":100,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":80}}),
            false,
        );
        t.add(&Tokens::read(&json!({"input_tokens":300,"input_tokens_details":{"cached_tokens":0},"output_tokens":1}),false));
        assert_eq!(t.hit_rate(), Some(0.2));
        assert_eq!(t.output_tokens, Some(10));
        t.add(&Tokens::read(&Value::Null, false));
        assert_eq!(t.hit_rate(), None);
        assert_eq!(t.input_tokens, None);
    }
    #[test]
    fn claude_cache_reads_and_writes_are_separate_from_uncached_input() {
        let t = Tokens::read(
            &json!({"input_tokens":10,"cache_read_input_tokens":80,"cache_creation_input_tokens":10}),
            true,
        );
        assert_eq!(t.input_tokens, Some(100));
        assert_eq!(t.hit_rate(), Some(0.8));
    }
}

#[test]
fn prefix_measures_exact_bytes_and_resets_on_changed_instructions() {
    let mut prefix = Prefix::default();
    assert_eq!(prefix.observe("sys".into(), "абв".into()), 0);
    assert_eq!(prefix.observe("sys".into(), "аб!".into()), 7);
    assert_eq!(prefix.observe("syX".into(), "аб!".into()), 2);
}
