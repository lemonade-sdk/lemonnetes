use std::time::{Duration, Instant};

use bytes::Bytes;
use serde_json::json;

use super::*;
use crate::fields::Route::*;
use crate::fields::tests::{checks, for_the_engine};
use crate::harness::*;

#[test]
fn the_other_engines_routes_take_only_the_fields_lemonade_lists_for_them() {
    for (route, body) in [
        (
            Embeddings,
            json!({"model": "m", "input": ["a", "b"], "encoding_format": "base64"}),
        ),
        (
            Rerank,
            json!({"model": "m", "query": "q", "documents": ["a", "b"], "top_n": 1}),
        ),
        (
            Speech,
            json!({"model": "m", "input": "hi", "voice": "af_sky", "speed": 1.0, "response_format": "pcm"}),
        ),
        (
            ImageGenerations,
            json!({"model": "m", "prompt": "an apple", "size": "256x256", "n": 1, "response_format": "b64_json", "steps": 1, "cfg_scale": 1.0, "seed": 7}),
        ),
    ] {
        assert_eq!(sent(route, &body), for_the_engine(&body), "{route:?}");
    }
    let field = r#"{"model": "m", "$": 1}"#;
    for (route, unlisted) in [
        (Embeddings, &["dimensions", "embd_normalize"][..]),
        (Rerank, &["return_documents"]),
        (Speech, &["reference_wav_b64", "stream"]),
        (ImageGenerations, &["image"]),
    ] {
        checks(route, field, "field_not_served", unlisted);
    }
    checks(Embeddings, field, "operator_field", &["ctx_size"]);
}

#[test]
fn an_image_or_speech_request_beyond_one_pods_share_of_work_is_refused() {
    let image = r#"{"model": "m", "prompt": "p", $}"#;
    let beyond = [
        r#""n": 2"#,
        r#""size": "4096x4096""#,
        r#""size": 512"#,
        r#""steps": 51"#,
        r#""n": 0"#,
        r#""n": 1.5"#,
        r#""n": "8""#,
        r#""steps": 0"#,
        r#""steps": 4.5"#,
        // As an int, Lemonade reads this as 1,000 steps.
        r#""steps": -4294966296"#,
        r#""steps": 4294967297"#,
    ];
    checks(ImageGenerations, image, "field_out_of_range", &beyond);
    let within = r#""n": 1, "size": "1024x1024", "steps": 50"#;
    checks(ImageGenerations, image, "", &[within]);
    let many = format!("[{}0]", "0,".repeat(4 << 20));
    for (route, field) in [
        (Speech, "input"),
        (ImageGenerations, "size"),
        (ImageGenerations, "steps"),
    ] {
        let body = format!(r#"{{"model": "m", "{field}": {many}}}"#);
        assert_eq!(check_refused(route, &body), "field_out_of_range", "{field}");
    }
    let speed = r#"{"model": "m", "input": "hi", "speed": $}"#;
    let beyond = ["0", "0.01", "0.24", "4.01", "-1", "\"1\"", "[1]"];
    checks(Speech, speed, "field_out_of_range", &beyond);
    checks(Speech, speed, "", &["0.25", "1", "4.0"]);
    let speech = |chars: usize| json!({"model": "m", "input": "é".repeat(chars)}).to_string();
    assert_eq!(check_refused(Speech, &speech(MAX_SPEECH_CHARS)), "");
    assert_eq!(
        check_refused(Speech, &speech(MAX_SPEECH_CHARS + 1)),
        "field_out_of_range"
    );
}

#[test]
fn an_image_of_any_shape_within_the_pixel_budget_is_served_and_others_refused() {
    let size = r#"{"model": "m", "prompt": "p", "size": "$"}"#;
    let within = [
        "64x64", "256x256", "1024x576", "576x1024", "768x1344", "2048x512",
    ];
    checks(ImageGenerations, size, "", &within);
    let beyond = [
        "1024x1088",
        "2048x1024",
        "4096x64",
        "1000x1000",
        "0x0",
        "-64x64",
        "+64x64",
        "0064x064",
        "1024X1024",
        "1024x1024x1",
        "x",
        "",
    ];
    checks(ImageGenerations, size, "field_out_of_range", &beyond);
}

#[test]
fn an_image_prompt_holding_stable_diffusions_settings_block_is_refused() {
    let prompt = r#"{"model": "m", "prompt": "$"}"#;
    let controls = [
        r#"an apple <sd_cpp_extra_args>{\"width\": 4096}</sd_cpp_extra_args>"#,
        r#"an apple \u003csd_cpp_extra_args\u003e{\"sample_params\": {\"sample_steps\": 1000}}"#,
        "an apple </sd_cpp_extra_args>",
    ];
    checks(ImageGenerations, prompt, "prompt_control", &controls);
    checks(ImageGenerations, prompt, "", &["an apple with sd and cpp"]);
    let array = r#"{"model": "m", "prompt": ["sd_cpp_extra_args"]}"#;
    assert_eq!(check_refused(ImageGenerations, array), "field_out_of_range");
    let speech = r#"{"model": "m", "input": "<sd_cpp_extra_args>"}"#;
    assert_eq!(check_refused(Speech, speech), "");
}

#[tokio::test]
async fn a_form_goes_to_the_engine_rebuilt_from_its_served_parts_with_the_engines_model() {
    // Audio holding the boundary, though not after a line break, as any bytes may.
    let audio: &[u8] = b"RIFF--b0\r\n-\x00\xff";
    let path = Some("../../etc/speech.wav");
    let body = form(
        "b0",
        &[
            ("model", None, b"Whisper-Tiny"),
            ("file", path, audio),
            ("language", None, b"en"),
        ],
    );
    let content_type = "multipart/form-data; boundary=b0";
    let checked = check_form(Transcriptions, Some(content_type), body)
        .await
        .unwrap();
    assert_eq!(checked.model, "Whisper-Tiny");
    assert_eq!(checked.content_type(), content_type);
    let sent = Bytes::from(checked.body_for("user.engine"));
    let sent = futures::stream::once(async move { Ok::<_, std::convert::Infallible>(sent) });
    let mut read = multer::Multipart::new(sent, "b0");
    let mut parts = Vec::new();
    while let Some(part) = read.next_field().await.unwrap() {
        let (name, file) = (
            part.name().unwrap().to_owned(),
            part.file_name().map(str::to_owned),
        );
        parts.push((name, file, part.bytes().await.unwrap()));
    }
    let file = Some("audio.wav".to_owned());
    let want = [
        ("model".to_owned(), None, Bytes::from_static(b"user.engine")),
        ("file".to_owned(), file, Bytes::from_static(audio)),
        ("language".to_owned(), None, Bytes::from_static(b"en")),
    ];
    assert_eq!(parts, want);
}

#[tokio::test]
async fn a_form_with_a_part_not_served_twice_or_without_a_model_is_refused() {
    let content_type = Some("multipart/form-data; boundary=b0");
    let model = ("model", None, &b"m"[..]);
    for (parts, code) in [
        (
            &[model, ("file_path", None, b"/etc/passwd")][..],
            "field_not_served",
        ),
        (&[model, ("model", None, b"other")], "duplicate_field"),
        (&[("file", Some("a.wav"), b"RIFF")], "missing_model"),
        (&[("model", Some("m.wav"), b"m")], "missing_model"),
    ] {
        let refused = form_refused(content_type, form("b0", parts)).await;
        assert_eq!(refused, code, "{code}");
    }
    let body = form("b0", &[model]);
    let quoted = Some("multipart/form-data; boundary=\"b 0\"");
    for content_type in [None, Some("application/json"), quoted] {
        let code = form_refused(content_type, body.clone()).await;
        assert_eq!(code, "invalid_form", "{content_type:?}");
    }
    let unformed = Bytes::from_static(b"not a form");
    assert_eq!(form_refused(content_type, unformed).await, "invalid_form");
}

#[tokio::test]
async fn a_form_of_many_parts_or_many_headers_is_refused_at_the_first_part_it_cant_take() {
    let content_type = Some("multipart/form-data; boundary=b0");
    let file = ("file", Some("a.wav"), &b"RIFF"[..]);
    let many: Vec<_> = std::iter::once(("model", None, &b"m"[..]))
        .chain(std::iter::repeat_n(file, 100_000))
        .collect();
    let unserved = vec![("x", None, &b"1"[..]); 100_000];
    let mut headers = b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n".to_vec();
    for n in 0..10_000 {
        headers.extend_from_slice(format!("X-{n}: 1\r\n").as_bytes());
    }
    headers.extend_from_slice(b"\r\nm\r\n--b0--\r\n");
    for (body, code) in [
        (form("b0", &many), "duplicate_field"),
        (form("b0", &unserved), "field_not_served"),
        (Bytes::from(headers), "invalid_form"),
    ] {
        let started = Instant::now();
        assert_eq!(form_refused(content_type, body).await, code);
        assert!(started.elapsed() < Duration::from_secs(10), "{code}");
    }
}
