use clap::{ArgAction, Args, Parser, ValueEnum};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AsrBackend {
    /// faster-whisper lokal (venv Python)
    Local,
    /// API OpenAI-compatible /audio/transcriptions (Groq, OpenAI, speaches, dll)
    Api,
}

/// Semua konfigurasi bisa lewat flag, environment variable, atau file .env
/// (./.env atau ~/.config/vidsub/config.env).
#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[command(next_help_heading = "Konfigurasi (bisa juga via env / .env)")]
pub struct Config {
    /// Base URL API LLM OpenAI-compatible (Ollama, OpenRouter, LM Studio, dll)
    #[arg(long, env = "VIDSUB_LLM_URL", default_value = "http://localhost:11434/v1", global = true)]
    pub llm_url: String,

    /// API key LLM (kosongkan untuk Ollama lokal)
    #[arg(long, env = "VIDSUB_LLM_KEY", hide_env_values = true, global = true)]
    pub llm_key: Option<String>,

    /// Nama model LLM
    #[arg(long, env = "VIDSUB_LLM_MODEL", default_value = "qwen2.5:7b-instruct", global = true)]
    pub llm_model: String,

    #[arg(long, env = "VIDSUB_LLM_TEMPERATURE", default_value_t = 0.3, global = true)]
    pub llm_temperature: f32,

    /// reasoning_effort untuk model "thinking" (mis. none, low). Kosong = tidak dikirim.
    /// "none" mematikan mode berpikir Qwen3.5 dkk. di LM Studio: jauh lebih cepat untuk subtitle.
    #[arg(long, env = "VIDSUB_LLM_REASONING", global = true)]
    #[serde(default)]
    pub llm_reasoning: Option<String>,

    /// Kirim response_format=json_schema ke LLM supaya output selalu JSON valid
    /// (otomatis dimatikan bila provider menolak)
    #[arg(long, env = "VIDSUB_LLM_JSON_MODE", default_value_t = true, action = ArgAction::Set, global = true)]
    pub llm_json_mode: bool,

    /// Jumlah baris subtitle per request LLM
    #[arg(long, env = "VIDSUB_BATCH", default_value_t = 25, global = true)]
    pub batch_size: usize,

    /// Backend speech-to-text
    #[arg(long, env = "VIDSUB_ASR", value_enum, default_value_t = AsrBackend::Local, global = true)]
    pub asr: AsrBackend,

    /// Python dari venv yang punya faster-whisper (default: ~/whisper-env/bin/python, Windows: ~\\whisper-env\\Scripts\\python.exe)
    #[arg(long, env = "VIDSUB_WHISPER_PYTHON", global = true)]
    pub whisper_python: Option<PathBuf>,

    #[arg(long, env = "VIDSUB_WHISPER_MODEL", default_value = "large-v3", global = true)]
    pub whisper_model: String,

    #[arg(long, env = "VIDSUB_WHISPER_DEVICE", default_value = "cpu", global = true)]
    pub whisper_device: String,

    #[arg(long, env = "VIDSUB_WHISPER_COMPUTE", default_value = "int8", global = true)]
    pub whisper_compute: String,

    /// Lewati bagian hening dengan VAD: lebih cepat, tapi bisa melewatkan dialog pelan/berbisik
    #[arg(long, env = "VIDSUB_WHISPER_VAD", default_value_t = false, action = ArgAction::Set, global = true)]
    #[serde(default)]
    pub whisper_vad: bool,

    /// Buang baris yang isinya hanya interjeksi/desahan (啊啊, 嗯, ah, oh, mmm, haha)
    #[arg(long, env = "VIDSUB_DROP_INTERJECTIONS", default_value_t = false, action = ArgAction::Set, global = true)]
    #[serde(default)]
    pub drop_interjections: bool,

    /// Prompt awal whisper bila tidak diisi per transkripsi: contoh kalimat/istilah yang sering
    /// muncul, supaya whisper tidak menebak kata lain yang bunyinya mirip
    #[arg(long, env = "VIDSUB_WHISPER_PROMPT", global = true)]
    #[serde(default)]
    pub whisper_prompt: Option<String>,

    /// File glosarium untuk translate: satu istilah per baris, format `sumber = terjemahan`
    #[arg(long, env = "VIDSUB_GLOSSARY", global = true)]
    #[serde(default)]
    pub glossary: Option<PathBuf>,

    /// Thread CPU untuk whisper (0 = semua core)
    #[arg(long, env = "VIDSUB_WHISPER_THREADS", default_value_t = 0, global = true)]
    pub whisper_threads: usize,

    #[arg(long, env = "VIDSUB_ASR_API_URL", default_value = "https://api.groq.com/openai/v1", global = true)]
    pub asr_api_url: String,

    #[arg(long, env = "VIDSUB_ASR_API_KEY", hide_env_values = true, global = true)]
    pub asr_api_key: Option<String>,

    #[arg(long, env = "VIDSUB_ASR_API_MODEL", default_value = "whisper-large-v3", global = true)]
    pub asr_api_model: String,

    /// Folder hasil download (default: ~/Videos)
    #[arg(long, env = "VIDSUB_OUTPUT_DIR", global = true)]
    pub output_dir: Option<PathBuf>,
}

impl Config {
    pub fn whisper_python(&self) -> PathBuf {
        self.whisper_python
            .clone()
            .unwrap_or_else(|| default_whisper_python(&dirs::home_dir().unwrap_or_default(), cfg!(windows)))
    }

    pub fn output_dir(&self) -> PathBuf {
        self.output_dir.clone().unwrap_or_else(|| {
            dirs::video_dir()
                .or_else(|| dirs::home_dir().map(|h| h.join("Videos")))
                .unwrap_or_else(|| PathBuf::from("."))
        })
    }

    pub fn whisper_threads(&self) -> usize {
        if self.whisper_threads > 0 {
            self.whisper_threads
        } else {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
        }
    }

    pub fn print(&self) {
        let mask = |k: &Option<String>| match k {
            Some(k) if !k.is_empty() => format!("(terisi, {} karakter)", k.len()),
            _ => "(kosong)".into(),
        };
        println!("LLM");
        println!("  url          : {}", self.llm_url);
        println!("  model        : {}", self.llm_model);
        println!("  api key      : {}", mask(&self.llm_key));
        println!("  temperature  : {}", self.llm_temperature);
        println!("  reasoning    : {}", self.llm_reasoning.as_deref().unwrap_or("(default model)"));
        println!("  json mode    : {}", self.llm_json_mode);
        println!("  batch        : {} baris", self.batch_size);
        println!("ASR / transcribe");
        println!("  backend      : {:?}", self.asr);
        match self.asr {
            AsrBackend::Local => {
                println!("  python       : {}", self.whisper_python().display());
                println!(
                    "  model        : {} ({}/{}, {} thread, VAD {})",
                    self.whisper_model,
                    self.whisper_device,
                    self.whisper_compute,
                    self.whisper_threads(),
                    if self.whisper_vad { "aktif" } else { "mati" }
                );
            }
            AsrBackend::Api => {
                println!("  url          : {}", self.asr_api_url);
                println!("  model        : {}", self.asr_api_model);
                println!("  api key      : {}", mask(&self.asr_api_key));
            }
        }
        println!("  interjeksi   : {}", if self.drop_interjections { "dibuang" } else { "dipertahankan" });
        println!("  prompt       : {}", self.whisper_prompt.as_deref().unwrap_or("(kosong)"));
        println!("Translate");
        println!(
            "  glosarium    : {}",
            self.glossary.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(tidak ada)".into())
        );
        println!("Download");
        println!("  folder       : {}", self.output_dir().display());
    }
}

/// Python venv bawaan: `~/whisper-env/bin/python` (Linux/macOS) atau `~\whisper-env\Scripts\python.exe` (Windows).
fn default_whisper_python(home: &std::path::Path, windows: bool) -> PathBuf {
    if windows {
        home.join("whisper-env").join("Scripts").join("python.exe")
    } else {
        home.join("whisper-env/bin/python")
    }
}

/// Path file konfigurasi bersama CLI & GUI.
pub fn config_file() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("vidsub/config.env")
}

/// Muat ~/.config/vidsub/config.env lalu ./.env ke environment.
pub fn load_env() {
    let _ = dotenvy::from_path(config_file());
    let _ = dotenvy::dotenv();
}

#[derive(Parser)]
struct OnlyConfig {
    #[command(flatten)]
    cfg: Config,
}

/// Konfigurasi dari environment/.env (tanpa argumen CLI), untuk GUI.
pub fn load() -> Config {
    load_env();
    OnlyConfig::try_parse_from(["multitool"]).map(|o| o.cfg).unwrap_or_else(|_| {
        // nilai env rusak: pakai default murni
        unsafe_default()
    })
}

fn unsafe_default() -> Config {
    Config {
        llm_url: "http://localhost:11434/v1".into(),
        llm_key: None,
        llm_model: "qwen2.5:7b-instruct".into(),
        llm_temperature: 0.3,
        llm_reasoning: None,
        llm_json_mode: true,
        batch_size: 25,
        asr: AsrBackend::Local,
        whisper_python: None,
        whisper_model: "large-v3".into(),
        whisper_device: "cpu".into(),
        whisper_compute: "int8".into(),
        whisper_threads: 0,
        whisper_vad: false,
        drop_interjections: false,
        whisper_prompt: None,
        glossary: None,
        asr_api_url: "https://api.groq.com/openai/v1".into(),
        asr_api_key: None,
        asr_api_model: "whisper-large-v3".into(),
        output_dir: None,
    }
}

/// Simpan konfigurasi ke config.env. Baris lain (komentar, kunci tak dikenal) dipertahankan.
pub fn save(cfg: &Config) -> anyhow::Result<PathBuf> {
    let path = config_file();
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    let path_opt = |o: &Option<PathBuf>| o.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let values: Vec<(&str, String)> = vec![
        ("VIDSUB_LLM_URL", cfg.llm_url.clone()),
        ("VIDSUB_LLM_KEY", opt(&cfg.llm_key)),
        ("VIDSUB_LLM_MODEL", cfg.llm_model.clone()),
        ("VIDSUB_LLM_TEMPERATURE", cfg.llm_temperature.to_string()),
        ("VIDSUB_LLM_REASONING", opt(&cfg.llm_reasoning)),
        ("VIDSUB_LLM_JSON_MODE", cfg.llm_json_mode.to_string()),
        ("VIDSUB_BATCH", cfg.batch_size.to_string()),
        ("VIDSUB_ASR", format!("{:?}", cfg.asr).to_lowercase()),
        ("VIDSUB_WHISPER_PYTHON", path_opt(&cfg.whisper_python)),
        ("VIDSUB_WHISPER_MODEL", cfg.whisper_model.clone()),
        ("VIDSUB_WHISPER_DEVICE", cfg.whisper_device.clone()),
        ("VIDSUB_WHISPER_COMPUTE", cfg.whisper_compute.clone()),
        ("VIDSUB_WHISPER_THREADS", cfg.whisper_threads.to_string()),
        ("VIDSUB_WHISPER_VAD", cfg.whisper_vad.to_string()),
        ("VIDSUB_DROP_INTERJECTIONS", cfg.drop_interjections.to_string()),
        ("VIDSUB_WHISPER_PROMPT", opt(&cfg.whisper_prompt)),
        ("VIDSUB_GLOSSARY", path_opt(&cfg.glossary)),
        ("VIDSUB_ASR_API_URL", cfg.asr_api_url.clone()),
        ("VIDSUB_ASR_API_KEY", opt(&cfg.asr_api_key)),
        ("VIDSUB_ASR_API_MODEL", cfg.asr_api_model.clone()),
        ("VIDSUB_OUTPUT_DIR", path_opt(&cfg.output_dir)),
    ];
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut written = std::collections::HashSet::new();
    for line in existing.lines() {
        let key = line.split_once('=').map(|(k, _)| k.trim().trim_start_matches("export ").trim());
        match key.and_then(|k| values.iter().find(|(vk, _)| *vk == k)) {
            Some((k, v)) => {
                if written.insert(*k) && !v.is_empty() {
                    out.push(format!("{k}={}", quote(v)));
                }
            }
            None => out.push(line.to_string()),
        }
    }
    for (k, v) in &values {
        if !written.contains(k) && !v.is_empty() {
            out.push(format!("{k}={}", quote(v)));
        }
    }
    std::fs::write(&path, out.join("\n") + "\n")?;
    Ok(path)
}

fn quote(v: &str) -> String {
    if !v.chars().any(|c| c.is_whitespace() || "#\"'$\\".contains(c)) {
        v.to_string()
    } else if !v.contains('\'') {
        format!("'{v}'") // kutip tunggal = literal di dotenv
    } else {
        let esc = v.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
        format!("\"{esc}\"")
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn default_download_dir_is_plain_videos_folder() {
        let cfg = super::OnlyConfig::try_parse_from(["multitool"]).unwrap().cfg;
        if cfg.output_dir.is_some() {
            return; // VIDSUB_OUTPUT_DIR di environment menimpa default
        }
        let videos = dirs::video_dir().or_else(|| dirs::home_dir().map(|h| h.join("Videos"))).unwrap();
        assert_eq!(cfg.output_dir(), videos);
    }

    #[test]
    fn whisper_python_default_per_platform() {
        let home = std::path::Path::new("/home/u");
        assert_eq!(super::default_whisper_python(home, false), home.join("whisper-env/bin/python"));
        assert_eq!(
            super::default_whisper_python(home, true),
            home.join("whisper-env").join("Scripts").join("python.exe")
        );
    }

    #[test]
    fn quoting_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("c.env");
        let vals = ["simple", "with space", "has \"quote\" and $x", "back\\slash #hash", "it's $5"];
        let body: String = vals.iter().enumerate().map(|(i, v)| format!("K{i}={}\n", super::quote(v))).collect();
        std::fs::write(&f, body).unwrap();
        let parsed: Vec<(String, String)> = dotenvy::from_path_iter(&f).unwrap().map(|r| r.unwrap()).collect();
        for (i, v) in vals.iter().enumerate() {
            assert_eq!(parsed[i].1, *v, "value {i}");
        }
    }
}
