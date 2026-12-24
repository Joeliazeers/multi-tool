use crate::config::Config;
use crate::report;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct Llm {
    client: reqwest::blocking::Client,
    url: String,
    key: Option<String>,
    pub model: String,
    temperature: f32,
    reasoning: Option<String>,
    /// Kirim response_format=json_schema. Dimatikan otomatis kalau provider menolaknya.
    json_mode: AtomicBool,
}

impl Llm {
    pub fn new(cfg: &Config) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(900))
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            client,
            url: format!("{}/chat/completions", cfg.llm_url.trim_end_matches('/')),
            key: cfg.llm_key.clone().filter(|k| !k.is_empty()),
            model: cfg.llm_model.clone(),
            temperature: cfg.llm_temperature,
            reasoning: cfg.llm_reasoning.clone().filter(|r| !r.trim().is_empty()),
            json_mode: AtomicBool::new(cfg.llm_json_mode),
        })
    }

    /// `schema`: JSON Schema keluaran. Bila didukung provider, output dibatasi grammar
    /// sehingga selalu JSON valid dengan key yang diminta.
    pub fn chat(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        let mut body = json!({
            "model": self.model,
            "temperature": self.temperature,
            // Streaming: pembatalan dicek tiap potongan, dan memutus koneksi menghentikan server.
            "stream": true,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
        });
        if let Some(r) = &self.reasoning {
            body["reasoning_effort"] = json!(r);
        }
        if let Some(schema) = schema
            && self.json_mode.load(Ordering::Relaxed)
        {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {"name": "lines", "strict": true, "schema": schema},
            });
        }

        let mut last_err = anyhow!("tidak ada percobaan");
        for attempt in 0..4 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
            }
            report::check()?;
            let mut req = self.client.post(&self.url).json(&body);
            if let Some(k) = &self.key {
                req = req.bearer_auth(k);
            }
            let resp = match req.send() {
                Ok(r) => r,
                Err(e) => {
                    let hint = if e.is_connect() {
                        " — server LLM tidak bisa dihubungi (Ollama sudah jalan? cek --llm-url)"
                    } else {
                        ""
                    };
                    last_err = anyhow!("request LLM gagal: {e}{hint}");
                    continue;
                }
            };
            let status = resp.status();
            if status.is_success() {
                match read_stream(std::io::BufReader::new(resp), report::check) {
                    Ok(content) => return Ok(strip_think(&content)),
                    Err(e) if report::cancelled() => return Err(e),
                    Err(e) => {
                        last_err = e;
                        continue;
                    }
                }
            }
            let text = resp.text().unwrap_or_default();
            if status.as_u16() == 429 || status.is_server_error() {
                last_err = anyhow!("LLM HTTP {status}: {}", truncate(&text, 300));
                continue;
            }
            if status.as_u16() == 400 && body.get("response_format").is_some() && rejects_format(&text) {
                report::warn("provider menolak json_schema, lanjut tanpa response_format");
                self.json_mode.store(false, Ordering::Relaxed);
                body.as_object_mut().unwrap().remove("response_format");
                last_err = anyhow!("LLM HTTP {status}: {}", truncate(&text, 300));
                continue;
            }
            bail!("LLM HTTP {status}: {}", truncate(&text, 500));
        }
        Err(last_err)
    }

    /// Muat model di server lebih awal (di background) supaya request pertama tidak menunggu
    /// model dimuat ke RAM. Error diabaikan.
    pub fn warmup(&self) {
        let client = self.client.clone();
        let url = self.url.clone();
        let key = self.key.clone();
        let body = json!({
            "model": self.model,
            "max_tokens": 1,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
        });
        std::thread::spawn(move || {
            let mut req = client.post(&url).json(&body);
            if let Some(k) = &key {
                req = req.bearer_auth(k);
            }
            let _ = req.send();
        });
    }

    pub fn chat_json(&self, system: &str, user: &str, schema: &Value) -> Result<Value> {
        let s = self.chat(system, user, Some(schema))?;
        extract_json(&s)
    }
}

/// Daftar model dari endpoint OpenAI-compatible `/models` (Ollama juga mendukung).
pub fn list_models(cfg: &Config) -> Result<Vec<String>> {
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(8)).build()?;
    let mut req = client.get(format!("{}/models", cfg.llm_url.trim_end_matches('/')));
    if let Some(k) = cfg.llm_key.as_deref().filter(|k| !k.is_empty()) {
        req = req.bearer_auth(k);
    }
    let resp = req.send().map_err(|e| anyhow!("server LLM tidak bisa dihubungi: {e}"))?;
    if !resp.status().is_success() {
        bail!("server LLM HTTP {}", resp.status());
    }
    let v: Value = resp.json()?;
    let mut models: Vec<String> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    models.sort();
    Ok(models)
}

/// Baca respon chat/completions. SSE (`data: {...}`) digabung dari `delta.content`;
/// provider yang mengabaikan `stream` (JSON biasa) tetap didukung. `check` dipanggil tiap
/// baris: kalau error (dibatalkan), pembacaan berhenti dan koneksi ditutup.
fn read_stream(r: impl std::io::BufRead, check: impl Fn() -> Result<()>) -> Result<String> {
    let (mut out, mut raw, mut sse) = (String::new(), String::new(), false);
    for line in r.lines() {
        check()?;
        let line = line.context("stream LLM terputus")?;
        let Some(data) = line.strip_prefix("data:") else {
            if !sse {
                raw.push_str(&line);
                raw.push('\n');
            }
            continue;
        };
        sse = true;
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let v: Value = serde_json::from_str(data)
            .with_context(|| format!("potongan stream LLM tidak valid: {}", truncate(data, 300)))?;
        if let Some(e) = v.get("error") {
            bail!("LLM error: {}", truncate(&e.to_string(), 300));
        }
        if let Some(t) = v["choices"][0]["delta"]["content"].as_str() {
            out.push_str(t);
        }
    }
    if sse {
        return Ok(out);
    }
    let v: Value =
        serde_json::from_str(&raw).with_context(|| format!("respon LLM bukan JSON: {}", truncate(&raw, 300)))?;
    v["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("respon LLM tanpa content: {}", truncate(&raw, 300)))
}

/// Pesan error 400 menandakan provider tidak mendukung response_format / json_schema?
fn rejects_format(body: &str) -> bool {
    let b = body.to_lowercase();
    b.contains("response_format") || b.contains("json_schema")
}

/// Skema keluaran: object dengan key "1".."n", nilainya string (Plain) atau {src, out} (Echo).
fn schema_for(n: usize, mode: Mode) -> Value {
    let item = match mode {
        Mode::Plain => json!({"type": "string"}),
        Mode::Echo => json!({
            "type": "object",
            "properties": {"src": {"type": "string"}, "out": {"type": "string"}},
            "required": ["src", "out"],
            "additionalProperties": false,
        }),
    };
    let keys: Vec<String> = (1..=n).map(|k| k.to_string()).collect();
    json!({
        "type": "object",
        "properties": keys.iter().map(|k| (k.clone(), item.clone())).collect::<Map<String, Value>>(),
        "required": keys,
        "additionalProperties": false,
    })
}

/// Output LLM tidak bisa dibaca sebagai JSON. Beda dengan error koneksi/HTTP: server masih
/// hidup, jadi baris-baris itu bisa dicoba ulang satu per satu.
#[derive(Debug)]
struct BadOutput(String);

impl std::fmt::Display for BadOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "output LLM bukan JSON valid: {}", self.0)
    }
}

impl std::error::Error for BadOutput {}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Buang blok <think>...</think> dari model reasoning.
fn strip_think(s: &str) -> String {
    let mut out = s.to_string();
    while let Some(a) = out.find("<think>") {
        match out[a..].find("</think>") {
            Some(b) => out.replace_range(a..a + b + "</think>".len(), ""),
            None => {
                out.truncate(a);
                break;
            }
        }
    }
    out.trim().to_string()
}

pub fn extract_json(s: &str) -> Result<Value> {
    let s = s.trim();
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        return Ok(v);
    }
    if let (Some(a), Some(b)) = (s.find('{'), s.rfind('}'))
        && a < b
        && let Ok(v) = serde_json::from_str::<Value>(&s[a..=b])
    {
        return Ok(v);
    }
    Err(BadOutput(truncate(s, 200)).into())
}

/// Ambil teks dari value: "teks" atau {"text": "teks"}.
fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) if o.len() == 1 => o.values().next().and_then(value_text),
        Value::Object(o) => ["text", "translation", "line"]
            .iter()
            .find_map(|k| o.get(*k).and_then(value_text)),
        _ => None,
    }
}

/// Kalau model membungkus hasil, mis. {"lines": {...}}, buka bungkusnya.
fn unwrap_obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => {
            if !o.contains_key("1")
                && o.len() == 1
                && let Some(Value::Object(inner)) = o.values().next()
            {
                return inner.clone();
            }
            o
        }
        Value::Array(arr) => arr
            .into_iter()
            .enumerate()
            .map(|(i, v)| ((i + 1).to_string(), v))
            .collect(),
        _ => Map::new(),
    }
}

/// Cara memvalidasi keluaran LLM per baris.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// LLM menyalin teks sumber per baris (`src`) supaya pergeseran baris terdeteksi.
    /// Dipakai untuk translate (bahasa berbeda, jadi kemiripan teks tidak bisa dipakai).
    Echo,
    /// Hanya teks hasil. Lebih cepat (token keluaran ~setengah). Pemanggil wajib
    /// memvalidasi sendiri, mis. guard kemiripan untuk perapian dalam bahasa yang sama.
    Plain,
}

/// Istilah glosarium yang muncul di baris yang diproses. Hanya ini yang dikirim: daftar lengkap
/// membuat model kecil memakai istilah itu juga di baris yang tidak mengandungnya.
fn glossary_hits<'a>(glossary: &'a [(String, String)], obj: &Map<String, Value>) -> Vec<&'a (String, String)> {
    glossary
        .iter()
        .filter(|(term, _)| obj.values().any(|v| v.as_str().is_some_and(|s| s.contains(term.as_str()))))
        .collect()
}

fn build_user(
    before: &[String],
    after: &[String],
    obj: &Map<String, Value>,
    glossary: &[(String, String)],
    mode: Mode,
) -> String {
    let mut u = String::new();
    let mut ctx = |title: &str, lines: &[String]| {
        if !lines.is_empty() {
            u.push_str(title);
            for c in lines {
                u.push_str("- ");
                u.push_str(&c.replace('\n', " "));
                u.push('\n');
            }
            u.push('\n');
        }
    };
    ctx("Previous lines for context only (do NOT include them in the output):\n", before);
    // Baris sesudahnya membantu memahami potongan kalimat pendek (mis. satu kata).
    ctx("Following lines for context only (do NOT include them in the output):\n", after);
    let hits = glossary_hits(glossary, obj);
    if !hits.is_empty() {
        u.push_str("Glossary for terms that appear in these lines (use it only where the term is present):\n");
        for (a, b) in hits {
            u.push_str(&format!("- {a} => {b}\n"));
        }
        u.push('\n');
    }
    u.push_str("Lines to process:\n");
    u.push_str(&serde_json::to_string_pretty(&Value::Object(obj.clone())).unwrap());
    u.push_str(match mode {
        Mode::Echo => {
            "\n\nReturn ONLY a JSON object with exactly the same keys. Each value must be an object \
{\"src\": <the original line for that key, copied exactly>, \"out\": <the processed line>}. \
Process every key independently: \"out\" for a key may only contain the content of that key's own line."
        }
        Mode::Plain => {
            "\n\nReturn ONLY a JSON object with exactly the same keys, each value being the processed line. \
Process every key independently: the value for a key may only contain the content of that key's own line."
        }
    });
    u
}

/// Hasil satu baris dari LLM: teks keluaran + salinan sumber (untuk cek pergeseran).
struct Item {
    out: String,
    src: Option<String>,
}

fn item_of(v: &Value) -> Option<Item> {
    match v {
        Value::String(s) => Some(Item { out: s.clone(), src: None }),
        Value::Object(o) => {
            let out = ["out", "text", "translation", "line", "output"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_str))
                .map(str::to_string)
                .or_else(|| (o.len() == 1).then(|| o.values().next().and_then(value_text)).flatten())?;
            let src = ["src", "source", "original"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_str))
                .map(str::to_string);
            Some(Item { out, src })
        }
        _ => None,
    }
}

/// Salinan sumber cocok dengan baris aslinya? (mendeteksi baris yang bergeser)
fn echo_ok(original: &str, echo: Option<&str>) -> bool {
    let Some(echo) = echo else { return true };
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if norm(original) == norm(echo) {
        return true;
    }
    crate::util::dice(original, echo).is_none_or(|d| d >= 0.7)
}

/// Proses banyak baris lewat LLM per-batch. Urutan & jumlah baris selalu sama dengan input;
/// baris yang gagal diproses dikembalikan apa adanya (dengan peringatan).
pub fn map_lines(
    llm: &Llm,
    system: &str,
    glossary: &[(String, String)],
    texts: &[String],
    batch: usize,
    label: &str,
    mode: Mode,
) -> Result<Vec<String>> {
    let batch = batch.max(1);
    let total_batches = texts.len().div_ceil(batch);
    let mut out = Vec::with_capacity(texts.len());
    for (bi, start) in (0..texts.len()).step_by(batch).enumerate() {
        let end = (start + batch).min(texts.len());
        report::check()?;
        report::progress(
            Some(start as f64 / texts.len().max(1) as f64),
            format!("{label}: batch {}/{} (baris {}-{} dari {})", bi + 1, total_batches, start + 1, end, texts.len()),
        );
        let ctx = &texts[start.saturating_sub(3)..start];
        let after = &texts[end..(end + 3).min(texts.len())];
        out.extend(process_batch(llm, system, glossary, &texts[start..end], ctx, after, mode)?);
    }
    report::progress(Some(1.0), format!("{label}: {} baris selesai", texts.len()));
    Ok(out)
}

fn char_len(s: &str) -> f64 {
    s.chars().filter(|c| !c.is_whitespace()).count().max(1) as f64
}

fn process_batch(
    llm: &Llm,
    system: &str,
    glossary: &[(String, String)],
    lines: &[String],
    ctx: &[String],
    after: &[String],
    mode: Mode,
) -> Result<Vec<String>> {
    let mut result: Vec<Option<String>> = lines
        .iter()
        .map(|l| l.trim().is_empty().then(String::new))
        .collect();

    // idx: indeks baris di batch ini; ctx_for: konteks yang dikirim
    let request = |idx: &[usize], ctx_for: &[String], after_for: &[String]| -> Result<Map<String, Value>> {
        let obj: Map<String, Value> = idx
            .iter()
            .enumerate()
            .map(|(k, &i)| ((k + 1).to_string(), Value::String(lines[i].clone())))
            .collect();
        let user = build_user(ctx_for, after_for, &obj, glossary, mode);
        Ok(unwrap_obj(llm.chat_json(system, &user, &schema_for(idx.len(), mode))?))
    };

    let mut last_err = None;
    let mut any_ok = false;
    let attempts = if mode == Mode::Echo { 3 } else { 2 };
    for attempt in 1..=attempts {
        let pending: Vec<usize> = (0..lines.len()).filter(|&i| result[i].is_none()).collect();
        if pending.is_empty() {
            break;
        }
        match request(&pending, ctx, after) {
            Ok(map) => {
                any_ok = true;
                let mut shifted = 0;
                for (k, &i) in pending.iter().enumerate() {
                    let Some(item) = map.get(&(k + 1).to_string()).and_then(item_of) else {
                        continue;
                    };
                    if !echo_ok(&lines[i], item.src.as_deref()) {
                        shifted += 1;
                        continue;
                    }
                    let t = item.out.trim().to_string();
                    if !t.is_empty() {
                        result[i] = Some(t);
                    }
                }
                let missing = result.iter().filter(|r| r.is_none()).count();
                if missing > 0 {
                    report::warn(format!(
                        "{missing} baris belum valid ({shifted} bergeser), coba lagi ({attempt}/{attempts})"
                    ));
                }
            }
            Err(e) => {
                if report::cancelled() {
                    return Err(e);
                }
                report::warn(format!("percobaan {attempt}/{attempts} gagal: {e}"));
                last_err = Some(e);
            }
        }
    }
    // Output rusak saja (server masih hidup): lanjut, baris dicoba per satu / dibiarkan asli.
    // Error koneksi/HTTP: server bermasalah, berhenti.
    if !any_ok
        && let Some(e) = last_err
        && e.downcast_ref::<BadOutput>().is_none()
    {
        return Err(e.context("LLM gagal berturut-turut, proses dihentikan"));
    }

    if mode == Mode::Plain {
        // Validasi diserahkan ke pemanggil; baris yang tidak dikembalikan tetap asli.
        return Ok(result.into_iter().zip(lines).map(|(r, l)| r.unwrap_or_else(|| l.clone())).collect());
    }

    // Baris yang panjangnya janggal dibanding baris lain (tanda penggabungan) diulang satu per satu.
    let mut ratios: Vec<f64> = (0..lines.len())
        .filter_map(|i| result[i].as_ref().filter(|_| char_len(&lines[i]) >= 12.0).map(|r| char_len(r) / char_len(&lines[i])))
        .collect();
    ratios.sort_by(|a, b| a.total_cmp(b));
    let median = ratios.get(ratios.len() / 2).copied();
    let mut redo: Vec<usize> = (0..lines.len()).filter(|&i| result[i].is_none()).collect();
    if let Some(m) = median.filter(|_| ratios.len() >= 4) {
        for i in 0..lines.len() {
            if let Some(r) = &result[i]
                && char_len(&lines[i]) >= 12.0
            {
                let ratio = char_len(r) / char_len(&lines[i]);
                if ratio > m * 1.9 || ratio < m / 2.2 {
                    redo.push(i);
                }
            }
        }
    }

    // Satu per satu, dengan konteks baris sebelumnya.
    for i in redo {
        report::check()?;
        let before: Vec<String> = if i >= 3 { lines[i - 3..i].to_vec() } else {
            ctx.iter().rev().take(3 - i).rev().cloned().chain(lines[..i].iter().cloned()).collect()
        };
        let next: Vec<String> = lines[i + 1..].iter().chain(after).take(3).cloned().collect();
        match request(&[i], &before, &next) {
            Ok(map) => {
                if let Some(item) = map.get("1").and_then(item_of).filter(|it| !it.out.trim().is_empty()) {
                    result[i] = Some(item.out.trim().to_string());
                }
            }
            Err(e) => report::warn(format!("baris gagal: {e}")),
        }
        if result[i].as_deref().is_none_or(str::is_empty) {
            report::warn(format!("baris dibiarkan asli: {}", lines[i].replace('\n', " ")));
            result[i] = Some(lines[i].clone());
        }
    }

    Ok(result.into_iter().map(|r| r.unwrap_or_default()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_extraction() {
        let v = extract_json("<x>```json\n{\"1\": \"a\"}\n```").unwrap();
        assert_eq!(v["1"], "a");
        assert_eq!(strip_think("<think>hmm</think>{\"a\":1}"), "{\"a\":1}");
        let m = unwrap_obj(json!({"lines": {"1": "x"}}));
        assert_eq!(m["1"], "x");
        assert_eq!(value_text(&json!({"text": "y", "id": 1})).unwrap(), "y");
        let it = item_of(&json!({"src": "a b", "out": "c"})).unwrap();
        assert_eq!((it.out.as_str(), it.src.as_deref()), ("c", Some("a b")));
    }

    #[test]
    fn stream_reading() {
        let ok = || Ok(());
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"1\\\": \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"\\\"a\\\"}\"}}]}\n\n",
            "data: [DONE]\n",
        );
        assert_eq!(read_stream(sse.as_bytes(), ok).unwrap(), r#"{"1": "a"}"#);
        // provider yang mengabaikan stream=true
        let plain = r#"{"choices":[{"message":{"content":"hai"}}]}"#;
        assert_eq!(read_stream(plain.as_bytes(), ok).unwrap(), "hai");
        // dibatalkan: berhenti di baris pertama
        let err = read_stream(sse.as_bytes(), || bail!("dibatalkan")).unwrap_err();
        assert_eq!(err.to_string(), "dibatalkan");
    }

    #[test]
    fn schema_shape() {
        let s = schema_for(2, Mode::Plain);
        assert_eq!(s["required"], json!(["1", "2"]));
        assert_eq!(s["properties"]["2"]["type"], "string");
        assert_eq!(s["additionalProperties"], false);
        let e = schema_for(1, Mode::Echo);
        assert_eq!(e["properties"]["1"]["required"], json!(["src", "out"]));
    }

    #[test]
    fn bad_output_is_distinguishable() {
        let e = extract_json("{\"1\": \"a\",
 算了 ...").unwrap_err();
        assert!(e.downcast_ref::<BadOutput>().is_some());
        assert!(anyhow!("request LLM gagal").downcast_ref::<BadOutput>().is_none());
        assert!(rejects_format("{\"error\":\"'response_format.type' must be 'json_schema' or 'text'\"}"));
        assert!(!rejects_format("{\"error\":\"model not found\"}"));
    }

    #[test]
    fn glossary_only_for_present_terms() {
        let g = vec![("舔".to_string(), "jilat".to_string()), ("哥哥".to_string(), "Mas".to_string())];
        let obj: Map<String, Value> = [("1".to_string(), json!("快舔"))].into_iter().collect();
        let u = build_user(&[], &[], &obj, &g, Mode::Echo);
        assert!(u.contains("- 舔 => jilat"), "{u}");
        assert!(!u.contains("Mas"), "{u}");
        assert!(!build_user(&[], &[], &obj, &[], Mode::Echo).contains("Glossary"));
    }

    #[test]
    fn echo_detects_shift() {
        assert!(echo_ok("and I will assure you", Some("and I will assure you")));
        assert!(!echo_ok(
            "and I will assure you that my first lecture will be very brief.",
            "I am delighted to be here, and I'm particularly delighted to be here on this".into()
        ));
        assert!(echo_ok("Hi", None));
    }
}
