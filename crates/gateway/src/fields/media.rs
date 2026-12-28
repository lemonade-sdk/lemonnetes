//! The other engines' routes, each within one pod's share of work: embeddings, rerank, speech,
//! images, and transcription forms.

use std::path::Path;

use bytes::Bytes;
use http::StatusCode;
use serde_json::value::RawValue;

use crate::fields::chat::beyond_one_answer;
use crate::fields::{Body, Checked, Route, field_not_served};
use crate::refusal::Refusal;

/// An image's pixels, at most: the largest default of Lemonade's stable-diffusion.cpp models,
/// 1024 a side, since a step's work grows with them; wide and tall images share the budget.
const MAX_IMAGE_PIXELS: u32 = 1024 * 1024;

/// An image's sides step by 64, the multiple every stable-diffusion.cpp model takes, up to 2048.
const IMAGE_SIDE_STEP: u32 = 64;
const MAX_IMAGE_SIDE: u32 = 2048;

/// Sampling steps an image may take: diffusers' default, beyond the 20 that Lemonade's slowest
/// stable-diffusion.cpp models default to.
const MAX_IMAGE_STEPS: i64 = 50;

/// The name of the block in which stable-diffusion.cpp's server takes its settings inside a prompt,
/// `<sd_cpp_extra_args>{...}</sd_cpp_extra_args>`.
const SD_CPP_CONTROL: &str = "sd_cpp_extra_args";

/// Characters of text one speech request may read: `OpenAI`'s limit, which its clients keep to.
const MAX_SPEECH_CHARS: usize = 4096;

/// Speaking speeds a speech request may ask for: `OpenAI`'s range. Kokoro's audio, and the work to
/// make it, grow as the speed falls: at 0.01, one sentence took 49 s and 16.8 MB.
const SPEECH_SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// Refuses a request that would start more work than its route allows, or an image request that
/// carries stable-diffusion.cpp's settings in its prompt.
pub(crate) fn within_bounds(route: Route, fields: &[(String, &RawValue)]) -> Result<(), Refusal> {
    let raw = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
    // Lemonade appends its settings to an image's prompt in this block, and stable-diffusion.cpp's
    // server reads the first, so one in the prompt would replace them, bounds and all.
    if route == Route::ImageGenerations
        && let Some(prompt) = raw("prompt")
    {
        match serde_json::from_str::<String>(prompt) {
            Ok(text) if text.contains(SD_CPP_CONTROL) => {
                return Err(Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "prompt_control",
                    format!(
                        "the prompt holds {SD_CPP_CONTROL}, which stable-diffusion.cpp reads as its settings"
                    ),
                ));
            }
            Ok(_) => {}
            Err(_) => {
                return Err(Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "field_out_of_range",
                    "prompt is text",
                ));
            }
        }
    }
    // One Lemonade pod holds every label's engines, so no request may start more work than it
    // takes. Each bounded field is read only as the scalar it should be: a wrong type is refused
    // before any array or object in it is built.
    let beyond = match route {
        Route::ImageGenerations => {
            // Lemonade narrows both to an int, so only integers in range go on.
            if raw("n").is_some_and(|n| serde_json::from_str::<i64>(n).ok() != Some(1)) {
                Some("n is 1".to_owned())
            } else if raw("size").is_some_and(|size| {
                !serde_json::from_str::<String>(size).is_ok_and(|size| {
                    size.split_once('x')
                        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                        .is_some_and(|(w, h)| {
                            [w, h].iter().all(|side| {
                                (IMAGE_SIDE_STEP..=MAX_IMAGE_SIDE).contains(side)
                                    && side % IMAGE_SIDE_STEP == 0
                            }) && w * h <= MAX_IMAGE_PIXELS
                                // The size goes on as sent, so only its plain spelling.
                                && size == format!("{w}x{h}")
                        })
                })
            }) {
                Some(format!(
                    "size is WIDTHxHEIGHT, each a multiple of {IMAGE_SIDE_STEP} up to {MAX_IMAGE_SIDE}, at most {MAX_IMAGE_PIXELS} pixels in all, such as 1024x1024 or 1024x576"
                ))
            } else if raw("steps").is_some_and(|steps| {
                !serde_json::from_str::<i64>(steps)
                    .is_ok_and(|steps| (1..=MAX_IMAGE_STEPS).contains(&steps))
            }) {
                Some(format!("steps is an integer from 1 to {MAX_IMAGE_STEPS}"))
            } else {
                None
            }
        }
        Route::Speech => {
            if raw("input").is_some_and(|input| {
                !serde_json::from_str::<String>(input)
                    .is_ok_and(|text| text.chars().count() <= MAX_SPEECH_CHARS)
            }) {
                Some(format!(
                    "input is text of at most {MAX_SPEECH_CHARS} characters"
                ))
            } else if raw("speed").is_some_and(|speed| {
                !serde_json::from_str::<f64>(speed)
                    .is_ok_and(|speed| SPEECH_SPEEDS.contains(&speed))
            }) {
                Some(format!(
                    "speed is a number from {} to {}",
                    SPEECH_SPEEDS.start(),
                    SPEECH_SPEEDS.end()
                ))
            } else {
                None
            }
        }
        Route::ChatCompletions | Route::Responses | Route::Messages => beyond_one_answer(raw),
        _ => None,
    };
    match beyond {
        Some(bound) => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "field_out_of_range",
            bound,
        )),
        None => Ok(()),
    }
}

/// Checks a multipart form for `route`, sent with `content_type`, and keeps its parts for
/// `Checked::body_for`, which builds the form again: what reaches Lemonade is only what the gateway
/// read here.
pub async fn check_form(
    route: Route,
    content_type: Option<&str>,
    body: Bytes,
) -> Result<Checked<'static>, Refusal> {
    let invalid = || {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_form",
            "the body is not a multipart/form-data form",
        )
    };
    let served = route.served().unwrap_or_default();
    let boundary = content_type
        .and_then(|value| multer::parse_boundary(value).ok())
        .filter(|boundary| {
            boundary.len() <= 70
                && boundary
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=?".contains(&b))
        })
        .ok_or_else(invalid)?;
    let mut form = multer::Multipart::new(
        futures::stream::once(async move { Ok::<_, std::convert::Infallible>(body) }),
        boundary.clone(),
    );
    let mut parts: Vec<(String, Option<String>, Bytes)> = Vec::new();
    while let Some(part) = form.next_field().await.map_err(|_| invalid())? {
        let name = part.name().ok_or_else(invalid)?.to_owned();
        if !served.contains(&name.as_str()) {
            return Err(field_not_served(&name, served));
        }
        if parts.iter().any(|(n, _, _)| *n == name) {
            return Err(Refusal::new(
                StatusCode::BAD_REQUEST,
                "duplicate_field",
                format!("{name} appears twice"),
            ));
        }
        // Only the extension, which is how Lemonade tells the audio's format, goes on.
        let file = part.file_name().map(|given| {
            Path::new(given)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                .map_or_else(|| "audio".to_owned(), |e| format!("audio.{e}"))
        });
        let data = part.bytes().await.map_err(|_| invalid())?;
        parts.push((name, file, data));
    }
    let model = parts
        .iter()
        .find(|(name, file, _)| name == "model" && file.is_none())
        .and_then(|(_, _, data)| std::str::from_utf8(data).ok())
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "missing_model",
                "the form names no model",
            )
        })?;
    Ok(Checked {
        route,
        body: Body::Form { boundary, parts },
        model,
        tools: false,
    })
}

#[cfg(test)]
mod tests;
