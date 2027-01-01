//! Export txt / srt / vtt / json (format Vibe) à partir des mots TinyASR.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct TimedWord {
    pub text: String,
    pub start: f32,
    pub end: f32,
    pub join: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimedSegment {
    pub start: f64,
    pub stop: f64,
    pub text: String,
}

pub fn join_words(words: &[TimedWord]) -> String {
    let mut out = String::new();
    for w in words {
        if w.text.is_empty() {
            continue;
        }
        if w.text == "\n" || w.text == "\n\n" {
            out.push_str(&w.text);
            continue;
        }
        if !out.is_empty()
            && !w.join
            && !out.ends_with('\n')
            && !w.text.starts_with([',', '.', ';', ':', '!', '?', '…', '。', '？', '！'])
        {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn ends_sentence(text: &str) -> bool {
    text.ends_with(['.', '!', '?', '…', '。', '！', '？'])
}

pub fn words_to_segments(words: &[TimedWord], gap_s: f32) -> Vec<TimedSegment> {
    let mut segments = Vec::new();
    let mut cur: Vec<&TimedWord> = Vec::new();
    let mut cur_start: Option<f32> = None;
    let mut cur_end: Option<f32> = None;

    let flush = |cur: &mut Vec<&TimedWord>,
                 cur_start: &mut Option<f32>,
                 cur_end: &mut Option<f32>,
                 segments: &mut Vec<TimedSegment>| {
        if cur.is_empty() {
            *cur_start = None;
            *cur_end = None;
            return;
        }
        let owned: Vec<TimedWord> = cur.iter().map(|w| (*w).clone()).collect();
        let text = join_words(&owned).trim().to_string();
        if !text.is_empty() {
            let start = cur_start.unwrap_or(0.0) as f64;
            let stop = cur_end.unwrap_or(start as f32) as f64;
            segments.push(TimedSegment {
                start: (start * 1000.0).round() / 1000.0,
                stop: ((stop.max(start)) * 1000.0).round() / 1000.0,
                text,
            });
        }
        cur.clear();
        *cur_start = None;
        *cur_end = None;
    };

    for w in words {
        if w.text == "\n" || w.text == "\n\n" {
            flush(&mut cur, &mut cur_start, &mut cur_end, &mut segments);
            continue;
        }
        if w.text.trim().is_empty() {
            continue;
        }
        if let Some(end) = cur_end {
            if w.start - end > gap_s {
                flush(&mut cur, &mut cur_start, &mut cur_end, &mut segments);
            }
        }
        if cur_start.is_none() {
            cur_start = Some(w.start);
        }
        cur_end = Some(w.end.max(w.start));
        cur.push(w);
        if ends_sentence(&w.text) {
            flush(&mut cur, &mut cur_start, &mut cur_end, &mut segments);
        }
    }
    flush(&mut cur, &mut cur_start, &mut cur_end, &mut segments);
    segments
}

pub fn serialize_vibe_json(segments: &[TimedSegment]) -> String {
    let mut out = String::from("[\n");
    for (i, seg) in segments.iter().enumerate() {
        let text_esc = serde_json::to_string(&seg.text).unwrap_or_else(|_| "\"\"".into());
        out.push_str(&format!(
            "\t{{\n\t\t\"start\": {},\n\t\t\"stop\": {},\n\t\t\"text\": {text_esc}\n\t}}",
            seg.start, seg.stop
        ));
        if i + 1 < segments.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

fn format_ts_srt(ms: u64) -> String {
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1_000;
    let milli = ms % 1_000;
    format!("{h:02}:{m:02}:{s:02},{milli:03}")
}

fn format_ts_vtt(ms: u64) -> String {
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1_000;
    let milli = ms % 1_000;
    format!("{h:02}:{m:02}:{s:02}.{milli:03}")
}

fn to_ms(sec: f64) -> u64 {
    (sec.max(0.0) * 1000.0).round() as u64
}

pub fn render(format: &str, words: &[TimedWord]) -> String {
    let segments = words_to_segments(words, 0.6);
    let plain = join_words(words);
    match format {
        "json" => {
            if segments.is_empty() {
                let t = plain.trim();
                if t.is_empty() {
                    "[]\n".into()
                } else {
                    serialize_vibe_json(&[TimedSegment {
                        start: 0.0,
                        stop: 0.0,
                        text: t.to_string(),
                    }])
                }
            } else {
                serialize_vibe_json(&segments)
            }
        }
        "srt" => {
            if segments.is_empty() {
                let t = plain.trim();
                if t.is_empty() {
                    String::new()
                } else {
                    format!("1\n00:00:00,000 --> 00:59:59,000\n{t}\n")
                }
            } else {
                let mut srt = String::new();
                for (i, seg) in segments.iter().enumerate() {
                    srt.push_str(&format!(
                        "{}\n{} --> {}\n{}\n\n",
                        i + 1,
                        format_ts_srt(to_ms(seg.start)),
                        format_ts_srt(to_ms(seg.stop)),
                        seg.text.trim()
                    ));
                }
                srt
            }
        }
        "vtt" => {
            if segments.is_empty() {
                let t = plain.trim();
                if t.is_empty() {
                    "WEBVTT\n\n".into()
                } else {
                    format!("WEBVTT\n\n00:00:00.000 --> 00:59:59.000\n{t}\n")
                }
            } else {
                let mut vtt = String::from("WEBVTT\n\n");
                for seg in &segments {
                    vtt.push_str(&format!(
                        "{} --> {}\n{}\n\n",
                        format_ts_vtt(to_ms(seg.start)),
                        format_ts_vtt(to_ms(seg.stop)),
                        seg.text.trim()
                    ));
                }
                vtt
            }
        }
        _ => {
            let t = plain.trim();
            if t.is_empty() {
                "\n".into()
            } else {
                format!("{t}\n")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vibe_json_from_words() {
        let words = vec![
            TimedWord {
                text: "Bonjour".into(),
                start: 0.5,
                end: 0.9,
                join: false,
            },
            TimedWord {
                text: "monde.".into(),
                start: 0.95,
                end: 1.4,
                join: false,
            },
        ];
        let body = render("json", &words);
        assert!(body.contains("\"start\": 0.5"));
        assert!(body.contains("\"stop\": 1.4"));
        assert!(body.contains("\"text\": \"Bonjour monde.\""));
        assert!(body.starts_with("[\n\t{"));
    }

    #[test]
    fn join_true_skips_space() {
        let words = vec![
            TimedWord {
                text: "你".into(),
                start: 0.0,
                end: 0.2,
                join: false,
            },
            TimedWord {
                text: "好".into(),
                start: 0.2,
                end: 0.4,
                join: true,
            },
        ];
        assert_eq!(join_words(&words), "你好");
    }
}
