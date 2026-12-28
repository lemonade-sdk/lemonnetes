use bytes::Bytes;
use serde_json::json;

use super::*;
use crate::harness::*;

#[test]
fn the_other_engines_routes_take_only_the_fields_lemonade_lists_for_them() {
    for (route, body) in [
        (
            Route::Embeddings,
            json!({"model": "m", "input": ["a", "b"], "encoding_format": "base64"}),
        ),
        (
            Route::Rerank,
            json!({"model": "m", "query": "q", "documents": ["a", "b"], "top_n": 1}),
        ),
        (
            Route::Speech,
            json!({"model": "m", "input": "hi", "voice": "af_sky", "speed": 1.0, "response_format": "pcm"}),
        ),
        (
            Route::ImageGenerations,
            json!({"model": "m", "prompt": "an apple", "size": "256x256", "n": 1, "response_format": "b64_json", "steps": 1, "cfg_scale": 1.0, "seed": 7}),
        ),
    ] {
        let mut expected = body.clone();
        expected["model"] = json!("user.engine");
        assert_eq!(sent(route, &body), expected, "{route:?}");
    }
    for (route, field) in [
        (Route::Embeddings, "dimensions"),
        (Route::Embeddings, "embd_normalize"),
        (Route::Rerank, "return_documents"),
        (Route::Speech, "reference_wav_b64"),
        (Route::Speech, "stream"),
        (Route::ImageGenerations, "image"),
    ] {
        let body = format!(r#"{{"model": "m", "{field}": 1}}"#);
        assert_eq!(
            check_refused(route, &body),
            "field_not_served",
            "{route:?} {field}"
        );
    }
    assert_eq!(
        check_refused(Route::Embeddings, r#"{"model": "m", "ctx_size": 1}"#),
        "operator_field"
    );
}

#[test]
fn an_image_or_speech_request_beyond_one_pods_share_of_work_is_refused() {
    for (route, body) in [
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "n": 2}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "size": "4096x4096"}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "size": 512}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "steps": 51}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "n": 0}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "n": 1.5}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "n": "8"}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "steps": 0}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "steps": 4.5}"#,
        ),
        // As an int, Lemonade reads this as 1,000 steps.
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "steps": -4294966296}"#,
        ),
        (
            Route::ImageGenerations,
            r#"{"model": "m", "prompt": "p", "steps": 4294967297}"#,
        ),
    ] {
        assert_eq!(check_refused(route, body), "field_out_of_range", "{body}");
    }
    let many = format!("[{}0]", "0,".repeat(4 << 20));
    for (route, field) in [
        (Route::Speech, "input"),
        (Route::ImageGenerations, "size"),
        (Route::ImageGenerations, "steps"),
    ] {
        let body = format!(r#"{{"model": "m", "{field}": {many}}}"#);
        assert_eq!(check_refused(route, &body), "field_out_of_range", "{field}");
    }
    let within = r#"{"model": "m", "prompt": "p", "n": 1, "size": "1024x1024", "steps": 50}"#;
    assert_eq!(check_refused(Route::ImageGenerations, within), "");
    let speech = |chars: usize| json!({"model": "m", "input": "é".repeat(chars)}).to_string();
    for speed in ["0", "0.01", "0.24", "4.01", "-1", "\"1\"", "[1]"] {
        let body = format!(r#"{{"model": "m", "input": "hi", "speed": {speed}}}"#);
        assert_eq!(
            check_refused(Route::Speech, &body),
            "field_out_of_range",
            "{speed}"
        );
    }
    for speed in ["0.25", "1", "4.0"] {
        let body = format!(r#"{{"model": "m", "input": "hi", "speed": {speed}}}"#);
        assert_eq!(check_refused(Route::Speech, &body), "", "{speed}");
    }
    assert_eq!(check_refused(Route::Speech, &speech(MAX_SPEECH_CHARS)), "");
    assert_eq!(
        check_refused(Route::Speech, &speech(MAX_SPEECH_CHARS + 1)),
        "field_out_of_range"
    );
}

#[test]
fn an_image_of_any_shape_within_the_pixel_budget_is_served_and_others_refused() {
    let size = |size: &str| json!({"model": "m", "prompt": "p", "size": size}).to_string();
    for within in [
        "64x64", "256x256", "1024x576", "576x1024", "768x1344", "2048x512",
    ] {
        assert_eq!(
            check_refused(Route::ImageGenerations, &size(within)),
            "",
            "{within}"
        );
    }
    for beyond in [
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
    ] {
        assert_eq!(
            check_refused(Route::ImageGenerations, &size(beyond)),
            "field_out_of_range",
            "{beyond}"
        );
    }
}

#[test]
fn an_image_prompt_holding_stable_diffusions_settings_block_is_refused() {
    for prompt in [
        r#"an apple <sd_cpp_extra_args>{\"width\": 4096}</sd_cpp_extra_args>"#,
        r#"an apple \u003csd_cpp_extra_args\u003e{\"sample_params\": {\"sample_steps\": 1000}}"#,
        "an apple </sd_cpp_extra_args>",
    ] {
        let body = format!(r#"{{"model": "m", "prompt": "{prompt}"}}"#);
        assert_eq!(
            check_refused(Route::ImageGenerations, &body),
            "prompt_control",
            "{prompt}"
        );
    }
    let array = r#"{"model": "m", "prompt": ["sd_cpp_extra_args"]}"#;
    assert_eq!(
        check_refused(Route::ImageGenerations, array),
        "field_out_of_range"
    );
    let plain = r#"{"model": "m", "prompt": "an apple with sd and cpp"}"#;
    assert_eq!(check_refused(Route::ImageGenerations, plain), "");
    let speech = r#"{"model": "m", "input": "<sd_cpp_extra_args>"}"#;
    assert_eq!(check_refused(Route::Speech, speech), "");
}

#[tokio::test]
async fn a_form_goes_to_the_engine_rebuilt_from_its_served_parts_with_the_engines_model() {
    // Audio holding the boundary, though not after a line break, as any bytes may.
    let audio: &[u8] = b"RIFF--b0\r\n-\x00\xff";
    let body = form(
        "b0",
        &[
            ("model", None, b"Whisper-Tiny"),
            ("file", Some("../../etc/speech.wav"), audio),
            ("language", None, b"en"),
        ],
    );
    let content_type = "multipart/form-data; boundary=b0";
    let checked = check_form(Route::Transcriptions, Some(content_type), body)
        .await
        .unwrap();
    assert_eq!(checked.model, "Whisper-Tiny");
    assert_eq!(checked.content_type(), content_type);
    let sent = checked.body_for("user.engine");
    let mut read = multer::Multipart::new(
        futures::stream::once(async move { Ok::<_, std::convert::Infallible>(Bytes::from(sent)) }),
        "b0",
    );
    let mut parts = Vec::new();
    while let Some(part) = read.next_field().await.unwrap() {
        let name = part.name().unwrap().to_owned();
        let file = part.file_name().map(str::to_owned);
        parts.push((name, file, part.bytes().await.unwrap()));
    }
    assert_eq!(
        parts,
        [
            ("model".to_owned(), None, Bytes::from_static(b"user.engine")),
            (
                "file".to_owned(),
                Some("audio.wav".to_owned()),
                Bytes::from_static(audio)
            ),
            ("language".to_owned(), None, Bytes::from_static(b"en")),
        ]
    );
}

#[tokio::test]
async fn a_form_with_a_part_not_served_twice_or_without_a_model_is_refused() {
    let content_type = Some("multipart/form-data; boundary=b0");
    for (parts, code) in [
        (
            &[
                ("model", None, &b"m"[..]),
                ("file_path", None, b"/etc/passwd"),
            ][..],
            "field_not_served",
        ),
        (
            &[("model", None, &b"m"[..]), ("model", None, b"other")][..],
            "duplicate_field",
        ),
        (
            &[("file", Some("a.wav"), &b"RIFF"[..])][..],
            "missing_model",
        ),
        (&[("model", Some("m.wav"), &b"m"[..])][..], "missing_model"),
    ] {
        assert_eq!(form_refused(content_type, form("b0", parts)).await, code);
    }
    let body = form("b0", &[("model", None, b"m")]);
    for content_type in [
        None,
        Some("application/json"),
        Some("multipart/form-data; boundary=\"b 0\""),
    ] {
        assert_eq!(
            form_refused(content_type, body.clone()).await,
            "invalid_form"
        );
    }
    assert_eq!(
        form_refused(content_type, Bytes::from_static(b"not a form")).await,
        "invalid_form"
    );
}

#[tokio::test]
async fn a_form_of_many_parts_or_many_headers_is_refused_at_the_first_part_it_cant_take() {
    let content_type = Some("multipart/form-data; boundary=b0");
    let many: Vec<(&str, Option<&str>, &[u8])> = std::iter::once(("model", None, &b"m"[..]))
        .chain(std::iter::repeat_n(
            ("file", Some("a.wav"), &b"RIFF"[..]),
            100_000,
        ))
        .collect();
    let unserved: Vec<(&str, Option<&str>, &[u8])> =
        std::iter::repeat_n(("x", None, &b"1"[..]), 100_000).collect();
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
        let started = std::time::Instant::now();
        assert_eq!(form_refused(content_type, body).await, code);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
