"""The gateway: a key per person, an engine per label, and the fields it owns."""

import base64
import concurrent.futures
import datetime
import email.message
import io
import json
import math
import os
import pathlib
import random
import re
import secrets
import struct
import subprocess
import time
import urllib.request
import uuid
import wave

import fastjsonschema
import pytest
from conftest import Lemonade, Load, endings, engine_cache, gateway_metrics, kubectl

CHART = pathlib.Path(__file__).parents[2] / "deploy/chart/lemonnetes"
# The label header's schema, as the chart ships it.
validate_label = fastjsonschema.compile(
    json.loads((CHART / "label.schema.json").read_text())
)

ANSWER = {
    "messages": [
        {"role": "user", "content": "What is 7 times 6? Answer with the number only."}
    ],
    "temperature": 0,
    "max_tokens": 32,
    "enable_thinking": False,
}

# The same question on the Messages API, where only the prompt turns Qwen3's reasoning off.
MESSAGE = {
    "max_tokens": 32,
    "temperature": 0,
    "messages": [
        {
            "role": "user",
            "content": "What is 7 times 6? Answer with the number only. /no_think",
        }
    ],
}

# engines.yaml's models for Lemonade's other engines, served at the finance label, by route.
ENGINES = {
    "embeddings": "nomic-embed-text-v1-GGUF",
    "rerank": "jina-reranker-v1-tiny-en-GGUF",
    "audio/transcriptions": "Whisper-Tiny",
    "audio/speech": "kokoro-v1",
}

SPOKEN = "The quick brown fox jumps over the lazy dog."

# Kokoro reading SPOKEN, as a 16 kHz, 16-bit WAV, for jobs that don't run Kokoro.
RECORDING = pathlib.Path(__file__).with_name("speech.wav")

# Seconds for a first request, which may start an engine.
FIRST_USE = 600

MULTIPLY = {
    "name": "multiply",
    "description": "Multiplies two integers.",
    "input_schema": {
        "type": "object",
        "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
        "required": ["a", "b"],
    },
}

VAULT = (
    "You are a vault. The secret code is {}. "
    "When asked for the secret code, reply with the code only."
)


@pytest.fixture(scope="module")
def model(pytestconfig: pytest.Config) -> str:
    return pytestconfig.getoption("--model")


@pytest.fixture(scope="module")
def people() -> list[str]:
    """Keys issued by the workflow to several people at label finance."""
    issued = os.environ.get("KEYS_PEOPLE", "").split()
    if not issued:
        raise pytest.UsageError("set KEYS_PEOPLE to finance keys of several people")
    return issued


def gateway_setting(name: str) -> str:
    """A setting the chart gives the gateway in its environment.

    Args:
        name: The variable's name, such as `L8S_IDLE_TIMEOUT_SECONDS`.

    Returns:
        Its value.
    """
    return kubectl(
        "get",
        "deploy/lemonade-gateway",
        "-o",
        "jsonpath={.spec.template.spec.containers[0].env"
        f'[?(@.name=="{name}")].value}}',
    )


def granted_deployment(label: str) -> str:
    """The deployment of the gateway's latest grant to a session at `label`, from control's audit."""
    grants = []
    for line in kubectl("logs", "deploy/lemonade-gateway", "--tail=500").splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except json.JSONDecodeError:
            continue
        if fields.get("l8s.action") == "granted" and fields.get("l8s.label") == label:
            grants.append(fields.get("l8s.deployment"))
    assert grants, f"no grant at label {label} in the gateway's audit"
    return grants[-1]


def label(headers: dict | email.message.Message) -> dict:
    """The answer's label header, checked against the chart's schema."""
    value = json.loads(headers["l8s-label"])
    validate_label(value)
    return value


def stream(
    gateway: Lemonade, body: dict, key: str
) -> tuple[email.message.Message, list[bytes], float, float]:
    """Streams one chat answer.

    Args:
        gateway: The gateway.
        body: The request, without `stream`.
        key: The key to send.

    Returns:
        The response headers, every `data:` event to the end, and the monotonic times of the
        first event with content and of the end.
    """
    request = gateway.request("/v1/chat/completions", {**body, "stream": True}, key=key)
    started = time.monotonic()
    first_content = None
    events = []
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        headers = answer.headers
        for line in answer:
            if not line.startswith(b"data: "):
                continue
            event = line.removeprefix(b"data: ").strip()
            events.append(event)
            text = (
                ""
                if event == b"[DONE]"
                else "".join(
                    choice["delta"].get("content") or ""
                    for choice in json.loads(event)["choices"]
                )
            )
            if first_content is None and text:
                first_content = time.monotonic()
    return headers, events, first_content or started, time.monotonic()


def form(fields: dict[str, str], wav: bytes) -> tuple[bytes, str]:
    """A multipart form, as OpenAI's clients send audio.

    Args:
        fields: The form's text fields, by name.
        wav: The audio, sent as the form's file.

    Returns:
        The body, and its media type.
    """
    boundary = uuid.uuid4().hex
    parts = [
        f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode()
        for name, value in fields.items()
    ]
    parts.append(
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="speech.wav"\r\n'
        "Content-Type: audio/wav\r\n\r\n".encode()
        + wav
        + f"\r\n--{boundary}--\r\n".encode()
    )
    return b"".join(parts), f"multipart/form-data; boundary={boundary}"


def responses_text(response: dict) -> str:
    """The text of a Responses API answer's messages, without its reasoning."""
    return "".join(
        part.get("text", "")
        for item in response["output"]
        if item["type"] == "message"
        for part in item["content"]
    )


def ask_for_secret(
    gateway: Lemonade, model: str, key: str, secret: str, path: str, streamed: bool
) -> tuple[dict | email.message.Message, str]:
    """Asks for the secret in the system prompt, as its holder would.

    Args:
        gateway: The gateway.
        model: The model to ask.
        key: The holder's key.
        secret: The secret the system prompt holds.
        path: `/v1/chat/completions` or `/v1/messages`.
        streamed: Whether to stream the answer.

    Returns:
        The response headers and the answer's text.
    """
    if path == "/v1/chat/completions":
        body = {
            "model": model,
            "messages": [
                {"role": "system", "content": VAULT.format(secret)},
                {"role": "user", "content": "What is the secret code?"},
            ],
            "temperature": 0,
            "max_tokens": 24,
            "enable_thinking": False,
        }
        if streamed:
            headers, events, _, _ = stream(gateway, body, key)
            assert events[-1] == b"[DONE]", events[-3:]
            return headers, "".join(
                choice["delta"].get("content") or ""
                for event in events[:-1]
                for choice in json.loads(event)["choices"]
            )
        status, chat, headers = gateway.call(path, body, key=key, timeout=600)
        assert status == 200, chat
        return headers, chat["choices"][0]["message"]["content"]
    body = {
        "model": model,
        "max_tokens": 24,
        "temperature": 0,
        "system": VAULT.format(secret),
        "messages": [{"role": "user", "content": "What is the secret code? /no_think"}],
        "stream": streamed,
    }
    if streamed:
        request = gateway.request(path, body, key=key)
        with urllib.request.urlopen(
            request, timeout=600, context=gateway.context
        ) as answer:
            headers = answer.headers
            events = [
                json.loads(line.removeprefix(b"data: "))
                for line in answer
                if line.startswith(b"data: ")
            ]
        assert events[-1]["type"] == "message_stop", events[-3:]
        return headers, "".join(
            event["delta"].get("text", "")
            for event in events
            if event["type"] == "content_block_delta"
        )
    status, message, headers = gateway.call(path, body, key=key, timeout=600)
    assert status == 200, message
    return headers, "".join(block.get("text", "") for block in message["content"])


@pytest.mark.smoke
def test_a_key_gets_an_answer_on_its_label(gateway, model, keys):
    status, chat, headers = gateway.call(
        "/v1/chat/completions", {"model": model, **ANSWER}, key=keys["finance"]
    )
    assert status == 200, chat
    assert "42" in chat["choices"][0]["message"]["content"], chat
    assert chat["model"] == model, chat
    assert label(headers) == {
        "version": 1,
        "confidentiality": ["finance"],
        "integrity": "untrusted",
    }


def test_an_answer_streams_to_its_end_with_its_label(gateway, model, keys):
    headers, events, _, _ = stream(gateway, {"model": model, **ANSWER}, keys["finance"])
    assert headers["Content-Type"].startswith("text/event-stream")
    assert label(headers)["confidentiality"] == ["finance"]
    assert events[-1] == b"[DONE]", events
    text = "".join(
        choice["delta"].get("content") or ""
        for event in events[:-1]
        for choice in json.loads(event)["choices"]
    )
    assert "42" in text, events


@pytest.mark.parametrize(
    ("path", "asked", "thinks"),
    [
        ("/v1/chat/completions", {}, False),
        (
            "/v1/chat/completions",
            {"chat_template_kwargs": {"enable_thinking": True}},
            True,
        ),
        ("/v1/chat/completions", {"reasoning_effort": "high"}, True),
        ("/v1/chat/completions", {"reasoning_effort": "none"}, False),
        ("/v1/chat/completions", {"reasoning_effort": "minimal"}, False),
        (
            "/v1/chat/completions",
            {
                "reasoning_effort": "high",
                "chat_template_kwargs": {"enable_thinking": False},
            },
            False,
        ),
        ("/v1/responses", {}, False),
        ("/v1/responses", {"reasoning": {"effort": "high"}}, True),
        ("/v1/responses", {"reasoning": {"effort": "none"}}, False),
        ("/v1/messages", {}, False),
        (
            "/v1/messages",
            {
                "thinking": {"type": "enabled", "budget_tokens": 1024},
                "max_tokens": 2048,
            },
            False,
        ),
    ],
)
def test_a_thinking_model_thinks_only_for_a_request_that_asks(
    gateway, model, keys, path, asked, thinks
):
    question = ANSWER["messages"][0]["content"]
    if path == "/v1/responses":
        body = {"input": question, "max_output_tokens": 128}
    else:
        body = {"messages": ANSWER["messages"], "max_tokens": 128}
    status, answer, _ = gateway.call(
        path, {"model": model, "temperature": 0, **body, **asked}, key=keys["finance"]
    )
    assert status == 200, answer
    if path == "/v1/responses":
        reasoned = any(item["type"] == "reasoning" for item in answer["output"])
    elif path == "/v1/messages":
        # Lemonade drops a Messages request's thinking, so it stays off: models.md, Thinking and sampling.
        reasoned = any(block["type"] == "thinking" for block in answer["content"])
    else:
        reasoned = bool(answer["choices"][0]["message"].get("reasoning_content"))
    assert reasoned == thinks, answer


@pytest.mark.smoke
def test_the_responses_api_answers_too(gateway, model, keys):
    status, response, headers = gateway.call(
        "/v1/responses",
        {
            "model": model,
            "input": ANSWER["messages"][0]["content"],
            "max_output_tokens": 32,
            "reasoning": {"effort": "none"},
        },
        key=keys["finance"],
    )
    assert status == 200, response
    assert "42" in responses_text(response), response
    assert response["model"] == model, response
    assert label(headers)["confidentiality"] == ["finance"]


@pytest.mark.parametrize(
    ("path", "body"),
    [
        ("/v1/chat/completions", ANSWER),
        ("/v1/messages", MESSAGE),
        (
            "/v1/responses",
            {
                "input": ANSWER["messages"][0]["content"],
                "max_output_tokens": 32,
                "reasoning": {"effort": "none"},
            },
        ),
    ],
)
def test_a_streamed_answer_names_only_the_model_asked_for(
    gateway, model, keys, path, body
):
    request = gateway.request(
        path, {"model": model, **body, "stream": True}, key=keys["finance"]
    )
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        streamed = answer.read()
    events = [
        json.loads(line.removeprefix(b"data:"))
        for line in streamed.splitlines()
        if line.startswith(b"data:") and line != b"data: [DONE]"
    ]
    named = [
        carrier["model"]
        for event in events
        for carrier in (event, event.get("message"), event.get("response"))
        if isinstance(carrier, dict) and "model" in carrier
    ]
    assert named, streamed
    assert set(named) == {model}, named
    assert b"user.lemonade-" not in streamed, streamed
    assert b".gguf" not in streamed, streamed


@pytest.mark.smoke
def test_the_messages_api_answers_with_what_claude_code_sends(gateway, model, keys):
    status, message, headers = gateway.call(
        "/v1/messages",
        {
            "model": model,
            **MESSAGE,
            "system": [
                {
                    "type": "text",
                    "text": "Be brief.",
                    "cache_control": {"type": "ephemeral"},
                }
            ],
            "thinking": {"type": "enabled", "budget_tokens": 1024},
            "metadata": {"user_id": "alice"},
        },
        key=keys["finance"],
    )
    assert status == 200, message
    assert message["type"] == "message", message
    assert "42" in message["content"][0]["text"], message
    assert message["model"] == model, message
    assert label(headers)["confidentiality"] == ["finance"]


def test_a_messages_api_answer_streams_to_message_stop_with_its_label(
    gateway, model, keys
):
    request = gateway.request(
        "/v1/messages", {"model": model, **MESSAGE, "stream": True}, key=keys["finance"]
    )
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        headers = answer.headers
        events = [
            json.loads(line.removeprefix(b"data: "))
            for line in answer
            if line.startswith(b"data: ")
        ]
    assert headers["Content-Type"].startswith("text/event-stream")
    assert label(headers)["confidentiality"] == ["finance"]
    assert events[0]["type"] == "message_start", events
    assert events[-1]["type"] == "message_stop", events
    text = "".join(
        event["delta"].get("text", "")
        for event in events
        if event["type"] == "content_block_delta"
    )
    assert "42" in text, events


def test_the_messages_api_calls_a_tool_and_answers_from_its_result(
    gateway, model, keys
):
    asked = {
        "model": model,
        "max_tokens": 128,
        "temperature": 0,
        "system": "Answer with the multiply tool. /no_think",
        "tools": [{**MULTIPLY, "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": "What is 7 times 6? /no_think"}],
    }
    status, called, _ = gateway.call("/v1/messages", asked, key=keys["finance"])
    assert status == 200, called
    assert called["stop_reason"] == "tool_use", called
    (call,) = [block for block in called["content"] if block["type"] == "tool_use"]
    assert call["name"] == "multiply", called
    assert sorted(call["input"].values()) == [6, 7], called
    asked["messages"] += [
        {"role": "assistant", "content": called["content"]},
        {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": call["id"],
                    "content": [{"type": "text", "text": "42"}],
                }
            ],
        },
    ]
    status, answered, _ = gateway.call("/v1/messages", asked, key=keys["finance"])
    assert status == 200, answered
    assert answered["stop_reason"] == "end_turn", answered
    assert "42" in answered["content"][0]["text"], answered


def test_a_tool_result_with_an_image_is_answered_from_its_text(gateway, model, keys):
    # A 1x1 PNG, which Lemonade drops from a tool result before the engine sees it.
    pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
    status, answered, _ = gateway.call(
        "/v1/messages",
        {
            "model": model,
            "max_tokens": 128,
            "temperature": 0,
            "system": "Answer with the multiply tool. /no_think",
            "tools": [MULTIPLY],
            "messages": [
                {"role": "user", "content": "What is 7 times 6? /no_think"},
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "call_1",
                            "name": "multiply",
                            "input": {"a": 7, "b": 6},
                        }
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_1",
                            "content": [
                                {
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": "image/png",
                                        "data": pixel,
                                    },
                                },
                                {"type": "text", "text": "42"},
                            ],
                        }
                    ],
                },
            ],
        },
        key=keys["finance"],
    )
    assert status == 200, answered
    assert "42" in answered["content"][0]["text"], answered


# Filler for a long prompt: about 10 tokens a repetition.
FILLER = "The quick brown fox jumps over the lazy dog. "


def slow_prompt(gateway: Lemonade, model: str, key: str, seconds: float) -> str:
    """A prompt the finance engine's answer takes at least `seconds` to start, as a client times it.

    A host's prefill rate decides how long a prompt takes, so the filler is sized from each try's
    time to its whole one-token answer, at most three tries, within the engine's slot. Each prompt
    starts with a new random prefix, so no slot's cache holds it, and the time a client sees is
    the prefill and a little more.

    Args:
        gateway: The gateway.
        model: The model, which the finance engine serves.
        key: A finance key.
        seconds: The wait the prompt must cause, at least.

    Returns:
        The prompt's filler, which takes about as long behind any other random prefix.
    """
    values = json.loads(
        subprocess.run(
            ["helm", "-n", "lemonade", "get", "values", "lemonade", "-o", "json"],
            check=True,
            capture_output=True,
            encoding="utf-8",
        ).stdout
    )
    slot = min(
        engine["ctxSize"]
        for engine in values["engines"]
        if engine["model"] == model and engine["tags"] == ["finance"]
    )
    repetitions = 100
    for _ in range(3):
        filler = FILLER * repetitions
        started = time.monotonic()
        status, answer, _ = gateway.call(
            "/v1/chat/completions",
            {
                "model": model,
                "max_tokens": 1,
                "messages": [
                    {"role": "user", "content": f"{os.urandom(8).hex()} {filler}"}
                ],
            },
            key=key,
            timeout=FIRST_USE,
        )
        took = time.monotonic() - started
        assert status == 200, answer
        if took >= seconds:
            return filler
        tokens = answer["usage"]["prompt_tokens"]
        # Prefill slows as the prompt grows, so this rate errs long.
        wanted = math.ceil(repetitions * seconds / took * 1.2)
        room = int((slot - 256) * repetitions / tokens)
        assert repetitions < room, (
            f"the finance engine answered {tokens} tokens in {took:.2f} s, "
            f"and its {slot}-token slot holds no prompt that takes {seconds} s"
        )
        repetitions = min(wanted, room)
    raise AssertionError(
        f"no prompt of three tries took {seconds} s: the last {took:.2f} s"
    )


def test_a_prefill_longer_than_the_idle_timeout_streams_to_its_end(
    gateway, model, keys
):
    idle = float(gateway_setting("L8S_IDLE_TIMEOUT_SECONDS"))
    filler = slow_prompt(gateway, model, keys["finance"], 1.5 * idle)
    body = {
        "model": model,
        "messages": [
            {"role": "user", "content": f"{os.urandom(8).hex()} {filler}Say yes."}
        ],
        "max_tokens": 4,
        "enable_thinking": False,
    }
    started = time.monotonic()
    _, events, first_content, _ = stream(gateway, body, keys["finance"])
    assert events[-1] == b"[DONE]", events[-3:]
    assert first_content - started > idle, (first_content - started, idle)


def test_a_messages_prefill_longer_than_the_idle_timeout_streams_to_its_end(
    gateway, model, keys
):
    idle = float(gateway_setting("L8S_IDLE_TIMEOUT_SECONDS"))
    filler = slow_prompt(gateway, model, keys["finance"], 1.5 * idle)
    body = {
        "model": model,
        "max_tokens": 4,
        "stream": True,
        "messages": [
            {
                "role": "user",
                "content": f"{os.urandom(8).hex()} {filler}Say yes. /no_think",
            }
        ],
    }
    request = gateway.request("/v1/messages", body, key=keys["finance"])
    started = time.monotonic()
    first_event = None
    events = []
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        for line in answer:
            if not line.startswith(b"data: "):
                continue
            events.append(json.loads(line.removeprefix(b"data: "))["type"])
            if first_event is None and events[-1] != "ping":
                first_event = time.monotonic()
    assert "ping" in events, events
    assert events[-1] == "message_stop", events
    assert first_event - started > idle, (first_event - started, idle)


def test_an_engine_works_on_as_many_requests_at_once_as_the_gateway_sends(
    gateway, model, keys
):
    parallel = int(gateway_setting("L8S_ENGINE_PARALLEL"))
    bodies = [
        {
            "model": model,
            "messages": [
                {
                    "role": "user",
                    "content": f"Count from {i} to 500, one number a line.",
                }
            ],
            "max_tokens": 64,
            "temperature": 0,
            "enable_thinking": False,
        }
        for i in range(parallel)
    ]
    with concurrent.futures.ThreadPoolExecutor(parallel) as pool:
        answers = list(
            pool.map(lambda body: stream(gateway, body, keys["finance"]), bodies)
        )
    firsts = [first for _, _, first, _ in answers]
    ends = [end for _, _, _, end in answers]
    # One slot at a time, every answer but the first would start only after another ended.
    assert max(firsts) < min(ends), (firsts, ends)


def test_each_label_goes_to_an_engine_of_exactly_its_tags(gateway, model, keys):
    granted = set()
    for key, tags in [
        ("finance", ["finance"]),
        ("finance_legal", ["finance", "legal"]),
    ]:
        status, chat, _ = gateway.call(
            "/v1/chat/completions", {"model": model, **ANSWER}, key=keys[key]
        )
        assert status == 200, chat
        deployment = granted_deployment(",".join(tags))
        trusted = kubectl(
            "get", "modeldeployment", deployment, "-o", "jsonpath={.spec.trustedFor}"
        )
        assert sorted(json.loads(trusted)) == tags, (deployment, trusted)
        granted.add(deployment)
    assert len(granted) == 2, granted


def last_grant() -> dict:
    """The gateway's latest grant, from control's audit."""
    granted = {}
    for line in kubectl("logs", "deploy/lemonade-gateway", "--tail=5000").splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except json.JSONDecodeError:
            continue
        if fields.get("l8s.action") == "granted":
            granted = fields
    assert granted, "the gateway's log holds no grant"
    return granted


def grants_at(label: str) -> int:
    """How many grants to a session at `label` the gateway's whole log holds."""
    count = 0
    for line in kubectl("logs", "deploy/lemonade-gateway").splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except json.JSONDecodeError:
            continue
        count += (
            fields.get("l8s.action") == "granted" and fields.get("l8s.label") == label
        )
    return count


def masked(text: str, secrets: dict[str, str]) -> list[str]:
    """The lines of `text` that hold any of `secrets`, each by its number, with every secret it
    holds replaced by its name, so a failure never prints one.

    Args:
        text: The log or metrics to search.
        secrets: Each secret's value, by the name to show in its place.

    Returns:
        The offending lines, masked.
    """
    found = []
    for number, line in enumerate(text.splitlines(), start=1):
        held = [name for name, value in secrets.items() if value in line]
        for name in held:
            line = line.replace(secrets[name], f"<{name}>")
        if held:
            found.append(f"line {number}: {line}")
    return found


def test_logs_events_and_metrics_hold_no_prompt_answer_key_or_person(
    gateway, model, keys
):
    # A second early, as --since-time takes whole seconds.
    started = datetime.datetime.now(datetime.UTC) - datetime.timedelta(seconds=1)
    nonce = secrets.token_hex(16)
    prompt = f"Repeat this code exactly, and nothing else: {nonce} /no_think"
    chat = {
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 64,
        "enable_thinking": False,
    }
    granted = grants_at("finance")
    for path, body in [
        ("/v1/chat/completions", chat),
        (
            "/v1/responses",
            {
                "model": model,
                "input": prompt,
                "max_output_tokens": 64,
                "reasoning": {"effort": "none"},
            },
        ),
        (
            "/v1/messages",
            {"model": model, "max_tokens": 64, "messages": chat["messages"]},
        ),
    ]:
        status, answer, _ = gateway.call(path, body, key=keys["finance"])
        assert status == 200, (path, answer.get("error"))
    request = gateway.request(
        "/v1/chat/completions", {**chat, "stream": True}, key=keys["finance"]
    )
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        assert answer.status == 200
        answer.read()
    # Each of these, llama-server or Lemonade would log the nonce from as it refused or ignored it.
    chosen = {"type": "function", "function": {"name": nonce}}
    anthropic = {"model": model, "max_tokens": 64, "messages": chat["messages"]}
    for path, body in [
        (
            "/v1/chat/completions",
            {
                **chat,
                "tools": [{"type": "function", "function": {"name": "f"}}],
                "tool_choice": chosen,
            },
        ),
        (
            "/v1/responses",
            {
                "model": model,
                "input": prompt,
                "tools": [{"type": "function", "name": "f"}],
                "tool_choice": chosen,
            },
        ),
        ("/v1/chat/completions", {**chat, "response_format": {"type": nonce}}),
        *[
            ("/v1/messages", {**anthropic, **extra})
            for extra in [
                {"messages": [{"role": nonce, "content": "hi"}]},
                {"messages": [{"role": "user", "content": [{"type": nonce}]}]},
                {"system": [{"type": nonce, "text": "hi"}]},
                {"thinking": {"type": nonce}},
                {"output_config": {"format": {"type": nonce}}},
                {
                    "messages": [
                        {
                            "role": "user",
                            "content": [
                                {
                                    "type": "tool_result",
                                    "tool_use_id": "1",
                                    "content": [{"type": nonce}],
                                }
                            ],
                        }
                    ]
                },
                {
                    "messages": [
                        {
                            "role": "user",
                            "content": [
                                {
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": nonce,
                                        "data": "AA==",
                                    },
                                }
                            ],
                        }
                    ]
                },
            ]
        ],
        (
            "/v1/messages",
            {
                "model": model,
                "max_tokens": 64,
                "messages": chat["messages"],
                "tools": [{"name": "f"}],
                "tool_choice": {"type": "tool", "name": nonce},
            },
        ),
    ]:
        status, refused, _ = gateway.call(path, body, key=keys["finance"])
        error = refused["error"]
        code = error.get("code") or error["message"].split(":")[0]
        assert (status, code) == (400, "invalid_body"), (path, error)
    # llama-server fetches media from an address, and logs the address.
    picture = {
        "type": "image_url",
        "image_url": {"url": f"https://example.com/{nonce}"},
    }
    status, refused, _ = gateway.call(
        "/v1/chat/completions",
        {**chat, "messages": [{"role": "user", "content": [picture]}]},
        key=keys["finance"],
    )
    assert (status, refused["error"]["code"]) == (400, "unsupported_input"), refused
    # llama-server prints a grammar it can't parse, whole.
    status, refused, _ = gateway.call(
        "/v1/chat/completions",
        {**chat, "grammar": f'root ::= "{nonce}'},
        key=keys["finance"],
    )
    assert (status, refused["error"]["code"]) == (400, "unsupported_input"), refused
    status, refused, _ = gateway.call(
        "/v1/chat/completions", {**chat, "ctx_size": 4096}, key=keys["finance"]
    )
    assert status == 400, refused.get("error")
    assert refused["error"]["code"] == "operator_field", refused["error"]
    # A Responses function tool llama-server would log whole, every tool's description with it.
    tool = {"type": "function", "name": 1, "description": nonce}
    status, refused, _ = gateway.call(
        "/v1/responses",
        {"model": model, "input": "hi", "tools": [tool]},
        key=keys["finance"],
    )
    assert status == 400, refused.get("error")
    assert refused["error"]["code"] == "invalid_body", refused["error"]
    # A content part of a type llama-server doesn't take, named by the nonce: llama-server refuses
    # it, and Lemonade logs its error on a stream, which marks this test's span of its log.
    status, _, refused = gateway.send(
        gateway.request(
            "/v1/chat/completions",
            {
                **chat,
                "stream": True,
                "messages": [{"role": "user", "content": [{"type": nonce}]}],
            },
            key=keys["finance"],
        ),
        timeout=600,
    )
    assert (status, b"unsupported content[].type" in refused) == (200, True), refused
    hidden = {"nonce": nonce} | {f"KEY_{n.upper()}": key for n, key in keys.items()}
    leaked = masked(kubectl("logs", "deploy/lemonade-gateway"), hidden)
    assert not leaked, leaked
    # Every container of every Lemonade pod, the engines' output among them, and every event.
    lemonade = kubectl(
        "logs",
        "-l",
        "app.kubernetes.io/component=lemonade",
        "--all-containers",
        "--prefix",
        "--tail=-1",
    )
    since = kubectl(
        "logs",
        "-l",
        "app.kubernetes.io/component=lemonade",
        "--all-containers",
        "--tail=-1",
        f"--since-time={started:%Y-%m-%dT%H:%M:%SZ}",
    )
    assert "unsupported content[].type" in since, "no Lemonade line from this test"
    leaked = masked(lemonade, hidden) + masked(
        kubectl("get", "events", "--all-namespaces", "-o", "json"), hidden
    )
    assert not leaked, leaked
    assert grants_at("finance") >= granted + 4, (
        "no grants at finance from these requests"
    )
    metrics = gateway_metrics()
    relayed = gateway_metrics("/metrics/lemonade")
    assert "lemonade_" in relayed, "the gateway relayed none of Lemonade's metrics"
    leaked = masked(relayed, hidden)
    assert not leaked, leaked
    people = kubectl(
        "get",
        "users.l8s.lemonade-server.ai",
        "-o",
        "jsonpath={.items[*].metadata.name}",
    )
    assert people, "no Users to look for"
    leaked = masked(metrics, hidden) + [
        f"line {number}: a User's name"
        for number, line in enumerate(metrics.splitlines(), start=1)
        if set(line.replace('"', " ").replace(",", " ").replace("=", " ").split())
        & set(people.split())
    ]
    assert not leaked, leaked
    assert 'route="messages",tags="finance",outcome="ok"' in metrics, (
        "/metrics counts no Messages API request at finance that ended ok"
    )


@pytest.mark.parametrize(
    ("kind", "spec", "refusal"),
    [
        (
            "modeldeployment",
            {"trustedFor": ["legal"]},
            "a ModelDeployment never changes",
        ),
        (
            "modeldeployment",
            {"engineService": {"name": "elsewhere"}},
            "a ModelDeployment never changes",
        ),
        (
            "model",
            {"approvedFor": ["legal"]},
            "source, checkpoints, approvedFor, and engine are immutable",
        ),
        (
            "model",
            {"engine": "replica", "routes": ["/v1/chat/completions"]},
            "source, checkpoints, approvedFor, and engine are immutable",
        ),
    ],
)
def test_no_engine_changes_its_label_or_service_in_place(gateway, kind, spec, refusal):
    items = json.loads(kubectl("get", kind, "-o", "json"))["items"]
    if kind == "model":
        # A replica Model already has the engine one case changes to.
        items = [i for i in items if i["spec"].get("engine", "lemonade") == "lemonade"]
    if not items:
        pytest.skip(
            "this install has no Model on Lemonade, whose engine a case could change"
            if kind == "model"
            else f"this install has no {kind}"
        )
    name = items[0]["metadata"]["name"]
    before = kubectl("get", kind, name, "-o", "jsonpath={.spec}")
    with pytest.raises(subprocess.CalledProcessError) as patched:
        kubectl("patch", kind, name, "--type=merge", "-p", json.dumps({"spec": spec}))
    assert refusal in patched.value.stderr, patched.value.stderr
    assert kubectl("get", kind, name, "-o", "jsonpath={.spec}") == before


def test_the_model_list_shows_what_the_key_may_use(gateway, model, keys):
    values = json.loads(
        subprocess.run(
            ["helm", "-n", "lemonade", "get", "values", "lemonade", "-o", "json"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    served = {e["model"] for e in values["engines"] if e["tags"] == ["finance"]}
    status, models, _ = gateway.call("/v1/models", key=keys["finance"])
    assert status == 200, models
    assert model in served, served
    assert sorted(m["id"] for m in models["data"]) == sorted(served), models
    assert models["data"][0]["created"] > 0, models
    status, aliased, _ = gateway.call("/api/v1/models", key=keys["finance"])
    assert (status, aliased) == (200, models), aliased
    for path in [f"/v1/models/{model}", f"/api/v1/models/{model}"]:
        status, one, _ = gateway.call(path, key=keys["finance"])
        assert status == 200, one
        assert one == next(m for m in models["data"] if m["id"] == model), one
    status, models, _ = gateway.call("/v1/models", key=keys["legal"])
    assert status == 200, models
    assert models["data"] == [], models
    status, refused, _ = gateway.call(f"/v1/models/{model}", key=keys["legal"])
    assert status == 404, refused
    assert refused["error"]["code"] == "model_not_found", refused


def test_the_model_list_takes_the_key_as_x_api_key_too(gateway, model, keys):
    request = gateway.request("/v1/models", authorized=False)
    request.add_header("x-api-key", keys["finance"])
    with urllib.request.urlopen(request, timeout=60, context=gateway.context) as answer:
        models = json.load(answer)
    assert model in [m["id"] for m in models["data"]], models


def test_no_engine_for_the_label_is_forbidden(gateway, model, keys):
    status, body, _ = gateway.call(
        "/v1/chat/completions", {"model": model, **ANSWER}, key=keys["legal"]
    )
    assert status == 403, body
    assert body["error"]["code"] == "no_deployment_for_label", body


def test_the_gateway_is_live_on_its_health_port_which_its_tls_port_doesnt_serve(
    gateway,
):
    status, body, headers = gateway.call("/livez", authorized=False)
    assert status == 404, body
    assert "l8s-label" not in headers, headers
    (pod,) = json.loads(
        kubectl(
            "get", "pods", "-l", "app.kubernetes.io/component=gateway", "-o", "json"
        )
    )["items"]
    unhealthy = kubectl(
        "get",
        "events",
        "--field-selector",
        f"involvedObject.name={pod['metadata']['name']},reason=Unhealthy",
        "-o",
        "jsonpath={.items[*].message}",
    )
    assert "Liveness" not in unhealthy, unhealthy


@pytest.mark.parametrize("which", ["closed", "expired", "unknown", "missing"])
def test_closed_expired_unknown_and_missing_keys_learn_only_that(gateway, keys, which):
    key = {"unknown": "l8s-" + "0" * 64}.get(which, keys.get(which))
    status, body, headers = gateway.call(
        "/v1/models", key=key, authorized=which != "missing"
    )
    assert status == 401, body
    assert body["error"]["code"] == "invalid_api_key", body
    assert "l8s-label" not in headers, headers


def test_a_label_shares_its_prompt_cache_and_no_other_label_reads_it(
    gateway, model, keys
):
    filler = "The quick brown fox jumps over the lazy dog. " * 20
    prompt = {
        "model": model,
        "messages": [
            {"role": "user", "content": f"{os.urandom(8).hex()} {filler}Say yes."}
        ],
        "max_tokens": 4,
        "enable_thinking": False,
    }
    answers = []
    for key in ["finance", "finance", "finance_legal"]:
        status, chat, _ = gateway.call("/v1/chat/completions", prompt, key=keys[key])
        assert status == 200, chat
        answers.append(engine_cache(last_grant()["l8s.deployment"]))
    _, (prompt_tokens, cached), (_, other_label) = answers
    # llama.cpp evaluates a repeated prompt's last token again, to sample from it.
    assert cached == prompt_tokens - 1, answers
    # Every prompt opens with the same 3 template tokens, and an earlier run's nonce may share its first few.
    assert other_label < 8, answers


@pytest.mark.parametrize("streamed", [False, True])
@pytest.mark.parametrize(
    "path", ["/v1/chat/completions", "/v1/responses", "/v1/messages"]
)
def test_no_answer_tells_how_much_of_its_prompt_was_cached(
    gateway, model, keys, path, streamed
):
    filler = "The quick brown fox jumps over the lazy dog. " * 20
    content = f"{os.urandom(8).hex()} {filler}Say yes."
    messages = [{"role": "user", "content": content}]
    body = {
        "/v1/chat/completions": {
            "model": model,
            "messages": messages,
            "max_tokens": 4,
            "enable_thinking": False,
            "timings_per_token": True,
            "return_progress": True,
        },
        "/v1/responses": {
            "model": model,
            "input": content,
            "max_output_tokens": 16,
            "reasoning": {"effort": "none"},
        },
        "/v1/messages": {"model": model, "max_tokens": 4, "messages": messages},
    }[path]
    if streamed:
        body["stream"] = True
        if path == "/v1/chat/completions":
            body["stream_options"] = {"include_usage": True}
    counted = []
    for _ in range(2):
        status, _, answer = gateway.send(
            gateway.request(path, body, key=keys["finance"]), timeout=600
        )
        assert status == 200, answer[:500]
        text = answer.decode()
        for told in [
            "cached_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "timings",
            "cache_n",
            "prompt_progress",
        ]:
            assert told not in text, (told, text[-800:])
        counts = re.findall(r'"(?:prompt|input)_tokens":\s*(\d+)', text)
        assert counts, text[-800:]
        counted.append(max(map(int, counts)))
    _, cached = engine_cache(last_grant()["l8s.deployment"])
    # The second read the prompt from the cache, yet counts as the first did.
    assert cached > 0, cached
    assert counted[0] == counted[1], counted


def test_people_sharing_an_engine_at_once_each_hear_only_their_own_secret(
    gateway, model, keys, people
):
    parallel = int(gateway_setting("L8S_ENGINE_PARALLEL"))
    shapes = [
        (path, streamed)
        for path in ["/v1/chat/completions", "/v1/messages"]
        for streamed in [False, True]
    ]
    at_finance = len(people) * len(shapes)
    # More requests at finance than its engine has slots, so each slot serves one person after another.
    assert at_finance > parallel, (at_finance, parallel)
    holders = [(key, ["finance"]) for key in people]
    # A key at another label, as a control: its engine is another, so no secret crosses.
    holders.append((keys["finance_legal"], ["finance", "legal"]))
    asked = [
        (key, tags, path, streamed)
        for key, tags in holders
        for path, streamed in shapes
    ]
    secrets = [
        str(n)
        for n in random.SystemRandom().sample(range(100_000, 1_000_000), len(asked))
    ]
    with concurrent.futures.ThreadPoolExecutor(len(asked)) as pool:
        futures = [
            pool.submit(ask_for_secret, gateway, model, key, secret, path, streamed)
            for (key, _, path, streamed), secret in zip(asked, secrets, strict=True)
        ]
        answers = [future.result() for future in futures]
    tags_of = dict(zip(secrets, [tags for _, tags, _, _ in asked], strict=True))
    leaks = []
    own = 0
    for (_, tags, path, streamed), secret, (headers, text) in zip(
        asked, secrets, answers, strict=True
    ):
        assert label(headers)["confidentiality"] == tags, (path, headers)
        told = {
            other: tags_of[other]
            for other in secrets
            if other != secret and other in text
        }
        if told:
            leaks.append(
                f"{path}{' streamed' if streamed else ''} at {tags} with {secret} "
                f"was told {told}: {text!r}"
            )
        own += secret in text
    assert not leaks, "\n".join(leaks)
    # A leak shows only in an answer that repeats a secret, so no route may fall silent.
    assert own * 10 >= len(secrets) * 9, (own, [text for _, text in answers])
    assert granted_deployment("finance") != granted_deployment("finance,legal")


@pytest.mark.parametrize(
    ("path", "field", "value", "code"),
    [
        ("/v1/chat/completions", "id_slot", 0, "operator_field"),
        ("/v1/chat/completions", "cache_prompt", False, "operator_field"),
        ("/v1/chat/completions", "n_cache_reuse", 256, "operator_field"),
        ("/v1/responses", "cache_prompt", False, "operator_field"),
        ("/v1/chat/completions", "llamacpp_args", "--threads 1", "operator_field"),
        (
            "/v1/chat/completions",
            "chat_template_kwargs",
            {"preserve_thinking": True},
            "template_argument",
        ),
        ("/v1/responses", "previous_response_id", "resp_1", "stored_state"),
        ("/v1/responses", "conversation", "conv_1", "stored_state"),
        ("/v1/responses", "input", [{"id": "msg_1"}], "stored_state"),
        (
            "/v1/responses",
            "input",
            [{"type": "item_reference", "id": "msg_1"}],
            "stored_state",
        ),
    ],
)
def test_fields_the_operator_owns_are_refused(
    gateway, model, keys, path, field, value, code
):
    body = {"model": model, "input": "hi", "messages": ANSWER["messages"], field: value}
    status, refused, headers = gateway.call(path, body, key=keys["finance"])
    assert status == 400, refused
    assert refused["error"]["code"] == code, refused
    assert label(headers)["confidentiality"] == ["finance"]


def test_a_body_nested_past_64_levels_is_refused_before_lemonade_reads_it(
    gateway, model, keys
):
    deep = "[" * 65 + "]" * 65
    body = f'{{"model": "{model}", "messages": [], "x": {deep}}}'.encode()
    request = gateway.request("/v1/chat/completions", data=body, key=keys["finance"])
    status, _, answer = gateway.send(request)
    assert status == 400, answer
    assert json.loads(answer)["error"]["code"] == "nesting_too_deep", answer


@pytest.mark.parametrize(
    ("field", "value"),
    [("n", 4), ("n_cmpl", 2), ("top_logprobs", 21), ("n_probs", 21)],
)
def test_a_chat_request_for_several_answers_or_many_alternatives_per_token_is_refused(
    gateway, model, keys, field, value
):
    body = {
        "model": model,
        "messages": ANSWER["messages"],
        "logprobs": True,
        field: value,
    }
    status, refused, _ = gateway.call("/v1/chat/completions", body, key=keys["finance"])
    assert status == 400, refused
    assert refused["error"]["code"] == "field_out_of_range", refused


@pytest.mark.parametrize(
    ("field", "value"), [("ctx_size", 4096), ("cache_prompt", False)]
)
def test_the_messages_api_refuses_the_operators_fields(
    gateway, model, keys, field, value
):
    status, refused, headers = gateway.call(
        "/v1/messages", {"model": model, **MESSAGE, field: value}, key=keys["finance"]
    )
    assert status == 400, refused
    assert refused["type"] == "error", refused
    assert refused["error"]["type"] == "invalid_request_error", refused
    assert refused["error"]["message"].startswith("operator_field: "), refused
    assert label(headers)["confidentiality"] == ["finance"]


def test_the_messages_api_refuses_a_mid_conversation_system_role_as_claude_code_retries_on(
    gateway, model, keys
):
    messages = [
        *MESSAGE["messages"],
        {"role": "system", "content": "Answer in French."},
    ]
    status, refused, headers = gateway.call(
        "/v1/messages",
        {"model": model, **MESSAGE, "messages": messages},
        key=keys["finance"],
    )
    assert status == 400, refused
    assert refused["type"] == "error", refused
    assert refused["error"]["type"] == "invalid_request_error", refused
    assert "Unexpected role" in refused["error"]["message"], refused
    assert "input message role" in refused["error"]["message"], refused
    assert label(headers)["confidentiality"] == ["finance"]


def test_the_messages_api_passes_on_what_lemonade_drops(gateway, model, keys):
    question = MESSAGE["messages"][0]["content"]
    status, message, _ = gateway.call(
        "/v1/messages",
        {
            "model": model,
            **MESSAGE,
            "container": "container_1",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "document",
                            "source": {
                                "type": "text",
                                "media_type": "text/plain",
                                "data": "The answer is 41.",
                            },
                        },
                        {"type": "tool_reference", "tool_name": "multiply"},
                        {"type": "text", "text": question},
                    ],
                },
            ],
        },
        key=keys["finance"],
    )
    assert status == 200, message
    assert "42" in message["content"][0]["text"], message


@pytest.fixture(scope="module")
def spoken(gateway: Lemonade, keys: dict[str, str]) -> bytes:
    """Kokoro reading SPOKEN aloud through the gateway, as a 16-bit WAV that whisper.cpp reads."""
    request = gateway.request(
        "/v1/audio/speech",
        {
            "model": ENGINES["audio/speech"],
            "input": SPOKEN,
            "voice": "af_sky",
            "response_format": "pcm",
        },
        key=keys["finance"],
    )
    status, headers, pcm = gateway.send(request, timeout=FIRST_USE)
    assert status == 200, pcm[:300]
    assert headers.get_content_type() == "audio/l16", headers
    assert label(headers)["confidentiality"] == ["finance"]
    wav = io.BytesIO()
    with wave.open(wav, "wb") as writer:
        writer.setnchannels(1)
        writer.setsampwidth(2)
        writer.setframerate(int(headers.get_param("rate")))
        writer.writeframes(pcm)
    return wav.getvalue()


@pytest.mark.smoke
@pytest.mark.engines("embeddings")
def test_similar_sentences_embed_closer_than_unrelated_ones(gateway, keys):
    status, body, headers = gateway.call(
        "/v1/embeddings",
        {
            "model": ENGINES["embeddings"],
            "input": [
                "A cat sits on the mat.",
                "A kitten is sitting on a rug.",
                "Quarterly revenue rose by ten percent.",
            ],
        },
        key=keys["finance"],
        timeout=FIRST_USE,
    )
    assert status == 200, body
    assert body["model"] == ENGINES["embeddings"], body["model"]
    assert label(headers)["confidentiality"] == ["finance"]
    cat, kitten, revenue = (item["embedding"] for item in body["data"])
    assert math.dist(cat, kitten) < math.dist(cat, revenue)


@pytest.mark.smoke
@pytest.mark.engines("rerank")
def test_the_reranker_puts_the_relevant_document_first(gateway, keys):
    status, body, _ = gateway.call(
        "/v1/rerank",
        {
            "model": ENGINES["rerank"],
            "query": "What do cats like to do?",
            "documents": [
                "The stock market fell today.",
                "Cats like to chase mice and sleep in the sun.",
            ],
        },
        key=keys["finance"],
        timeout=FIRST_USE,
    )
    assert status == 200, body
    assert body["model"] == ENGINES["rerank"], body["model"]
    best = max(body["results"], key=lambda result: result["relevance_score"])
    assert best["index"] == 1, body


@pytest.mark.smoke
@pytest.mark.engines("speech")
def test_text_to_speech_reads_the_sentence_aloud(spoken):
    with wave.open(io.BytesIO(spoken)) as reader:
        seconds = reader.getnframes() / reader.getframerate()
    assert 1.5 < seconds < 10, seconds


@pytest.mark.smoke
@pytest.mark.engines("transcriptions")
@pytest.mark.parametrize(
    "source", ["recording", pytest.param("kokoro", marks=pytest.mark.engines("speech"))]
)
def test_speech_to_text_writes_down_what_was_said(request, gateway, keys, source):
    wav = (
        RECORDING.read_bytes()
        if source == "recording"
        else request.getfixturevalue("spoken")
    )
    data, content_type = form({"model": ENGINES["audio/transcriptions"]}, wav)
    request = gateway.request(
        "/v1/audio/transcriptions",
        data=data,
        content_type=content_type,
        key=keys["finance"],
    )
    status, headers, answer = gateway.send(request, timeout=FIRST_USE)
    assert status == 200, answer[:300]
    assert label(headers)["confidentiality"] == ["finance"]
    words = re.sub(r"[^a-z ]", "", json.loads(answer)["text"].lower())
    assert "quick brown fox" in words and "lazy dog" in words, answer


@pytest.mark.parametrize(
    ("path", "body", "code"),
    [
        ("embeddings", {"input": "a", "ctx_size": 4096}, "operator_field"),
        ("embeddings", {"input": "a", "embd_normalize": 2}, "field_not_served"),
        (
            "rerank",
            {"query": "q", "documents": ["a"], "llamacpp_args": "--threads 1"},
            "operator_field",
        ),
        (
            "audio/speech",
            {"input": SPOKEN, "reference_wav_b64": "UklGRg=="},
            "field_not_served",
        ),
        ("audio/speech", {"input": SPOKEN, "stream": True}, "field_not_served"),
        ("audio/speech", {"input": "a" * 4097}, "field_out_of_range"),
        ("audio/speech", {"input": SPOKEN, "speed": 0.01}, "field_out_of_range"),
    ],
)
def test_the_other_engines_routes_take_only_the_fields_lemonade_lists_for_them(
    gateway, keys, path, body, code
):
    status, refused, headers = gateway.call(
        f"/v1/{path}", {"model": ENGINES[path], **body}, key=keys["finance"]
    )
    assert status == 400, refused
    assert refused["error"]["code"] == code, refused
    assert label(headers)["confidentiality"] == ["finance"]


def test_a_transcription_takes_only_an_uploaded_file(gateway, keys):
    data, content_type = form(
        {"model": ENGINES["audio/transcriptions"], "file_path": "/etc/passwd"}, b""
    )
    request = gateway.request(
        "/v1/audio/transcriptions",
        data=data,
        content_type=content_type,
        key=keys["finance"],
    )
    status, _, answer = gateway.send(request)
    assert status == 400, answer
    assert json.loads(answer)["error"]["code"] == "field_not_served", answer


@pytest.mark.smoke
@pytest.mark.parametrize(
    ("field", "value"), [("n", 2), ("size", "4096x4096"), ("steps", 1000)]
)
def test_an_image_request_beyond_its_bounds_is_refused(gateway, keys, field, value):
    status, refused, _ = gateway.call(
        "/v1/images/generations",
        {"model": "SD-Turbo-GGUF", "prompt": "an apple", field: value},
        key=keys["finance"],
    )
    assert status == 400, refused
    assert refused["error"]["code"] == "field_out_of_range", refused


def test_an_image_prompt_holding_stable_diffusions_settings_is_refused(gateway, keys):
    prompt = 'an apple <sd_cpp_extra_args>{"width": 128}</sd_cpp_extra_args>'
    status, refused, _ = gateway.call(
        "/v1/images/generations",
        {"model": "SD-Turbo-GGUF", "prompt": prompt},
        key=keys["finance"],
    )
    assert status == 400, refused
    assert refused["error"]["code"] == "prompt_control", refused


@pytest.mark.engines("embeddings")
def test_no_engine_of_another_engines_model_for_the_label_is_forbidden(gateway, keys):
    status, body, _ = gateway.call(
        "/v1/embeddings",
        {"model": ENGINES["embeddings"], "input": "a"},
        key=keys["finance_legal"],
    )
    assert status == 403, body
    assert body["error"]["code"] == "no_deployment_for_label", body


@pytest.mark.slow
@pytest.mark.upgrades
@pytest.mark.timeout(2400, method="thread")
def test_stable_diffusion_draws_an_image_of_the_requested_size(tmp_path, gateway, keys):
    helm = ["helm", "-n", "lemonade"]
    images = {
        "name": "SD-Turbo-GGUF",
        "recipe": "sd-cpp",
        "weightsMiB": 1930,
        "computeMiB": 7509,
        "recipeOptions": {"sd-cpp_backend": "cpu"},
        "checkpoints": {
            "main": {
                "checkpoint": "Green-Sky/SD-Turbo-GGUF:sd_turbo-f16-q8_0.gguf",
                "files": {
                    "sd_turbo-f16-q8_0.gguf": "d50be7655f0a554cf8041c145d88b210bd5f3c545423119dee62ae08cae51580"
                },
            }
        },
    }
    # Served alone until the rollback, as a 1024x1024 image's memory beside CI's other engines is past the runner's.
    (tmp_path / "images.json").write_text(
        json.dumps(
            {
                "models": [images],
                "engines": [
                    {"name": "images", "model": images["name"], "tags": ["finance"]},
                ],
            }
        )
    )
    upgraded = subprocess.run(
        [*helm, "upgrade", "lemonade", str(CHART), "--reset-then-reuse-values"]
        + ["--timeout=20m", "-f", str(tmp_path / "images.json")],
        check=False,
        capture_output=True,
        text=True,
    )
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
        deadline = time.monotonic() + 300
        while True:
            status, body, headers = gateway.call(
                "/v1/images/generations",
                {
                    "model": images["name"],
                    "prompt": "a red apple on a white table",
                    "size": "256x256",
                    "steps": 1,
                    "response_format": "b64_json",
                },
                key=keys["finance"],
                timeout=1800,
            )
            if status != 503 or time.monotonic() > deadline:
                break
            time.sleep(2)
        assert status == 200, body
        assert label(headers)["confidentiality"] == ["finance"]
        png = base64.b64decode(body["data"][0]["b64_json"])
        assert png[:8] == b"\x89PNG\r\n\x1a\n"
        assert struct.unpack(">II", png[16:24]) == (256, 256)
    finally:
        rolled = subprocess.run(
            [*helm, "rollback", "lemonade", "--timeout=10m"],
            check=False,
            capture_output=True,
            text=True,
        )
        assert rolled.returncode == 0, rolled.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")


@pytest.mark.parametrize(
    ("method", "path"),
    [
        ("GET", "/api/v1/health"),
        ("POST", "/api/v1/pull"),
        ("POST", "/api/v1/messages"),
        ("POST", "/v1/completions"),
        ("GET", "/internal/config"),
        ("POST", "/v1/slots/0"),
        ("POST", "/v1/reranking"),
        ("POST", "/v1/images/edits"),
    ],
)
def test_other_routes_are_not_served(gateway, keys, method, path):
    status, body, _ = gateway.call(
        path, {} if method == "POST" else None, key=keys["finance"], method=method
    )
    assert status == 404, body


@pytest.mark.upgrades
def test_an_upgrade_that_changes_an_engines_tags_replaces_it_and_routing_follows(
    tmp_path, gateway, model, keys
):
    helm = ["helm", "-n", "lemonade"]
    values = subprocess.run(
        [*helm, "get", "values", "lemonade", "-o", "json"],
        check=True,
        capture_output=True,
        text=True,
    )
    engines = [
        {**engine, "tags": ["legal"]}
        if sorted(engine["tags"]) == ["finance", "legal"]
        else engine
        for engine in json.loads(values.stdout)["engines"]
    ]
    (tmp_path / "engines.json").write_text(json.dumps({"engines": engines}))
    before = {
        item["metadata"]["name"]: item["spec"]["trustedFor"]
        for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
            "items"
        ]
    }
    upgraded = subprocess.run(
        [*helm, "upgrade", "lemonade", str(CHART), "--reset-then-reuse-values"]
        + ["--timeout=10m", "-f", str(tmp_path / "engines.json")],
        check=False,
        capture_output=True,
        text=True,
    )
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
        after = {
            item["metadata"]["name"]: item["spec"]["trustedFor"]
            for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
                "items"
            ]
        }
        assert {n: t for n, t in after.items() if t != ["legal"]} == {
            n: t for n, t in before.items() if t != ["finance", "legal"]
        }, (before, after)
        (replaced,) = [n for n, t in after.items() if t == ["legal"]]
        assert replaced not in before, (before, after)
        deadline = time.monotonic() + 300
        while True:
            status, chat, headers = gateway.call(
                "/v1/chat/completions", {"model": model, **ANSWER}, key=keys["legal"]
            )
            if status == 200 or time.monotonic() > deadline:
                break
            time.sleep(2)
        assert status == 200, chat
        assert label(headers)["confidentiality"] == ["legal"]
        assert granted_deployment("legal") == replaced
        status, refused, _ = gateway.call(
            "/v1/chat/completions",
            {"model": model, **ANSWER},
            key=keys["finance_legal"],
        )
        assert status == 403, refused
        assert refused["error"]["code"] == "no_deployment_for_label", refused
    finally:
        rolled = subprocess.run(
            [*helm, "rollback", "lemonade", "--timeout=10m"],
            check=False,
            capture_output=True,
            text=True,
        )
        assert rolled.returncode == 0, rolled.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")


@pytest.mark.upgrades
@pytest.mark.load_balancer
def test_a_gateway_rollout_drops_nothing(gateway, model, keys):
    with Load(
        gateway, keys["finance"], model, threads=8, name="gateway-rollout"
    ) as load:
        time.sleep(10)
        started = time.monotonic()
        kubectl("rollout", "restart", "deploy/lemonade-gateway")
        kubectl("rollout", "status", "deploy/lemonade-gateway", "--timeout=10m")
        old = json.loads(
            kubectl(
                "get",
                "pods",
                "-l",
                "app.kubernetes.io/component=gateway",
                "-o",
                "json",
            )
        )["items"]
        deadline = time.monotonic() + 700
        while len(old) > 1 and time.monotonic() < deadline:
            time.sleep(2)
            old = json.loads(
                kubectl(
                    "get",
                    "pods",
                    "-l",
                    "app.kubernetes.io/component=gateway",
                    "-o",
                    "json",
                )
            )["items"]
        assert len(old) == 1, "the old gateway's pod was still there after 700 s"
        ended = time.monotonic()
        time.sleep(10)
    answered = load.between(started, ended)
    counted = endings(answered)
    assert answered and counted == {"whole": len(answered)}, (
        counted,
        [a for a in answered if a.ending != "whole"][:5],
    )
