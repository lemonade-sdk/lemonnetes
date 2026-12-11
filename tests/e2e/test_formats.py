"""Tool calls and JSON answers through the gateway, as the CI model writes them: each parses, and holds to
the request's schema, which llama.cpp turns into a grammar."""

import json

import fastjsonschema
import pytest
from conftest import Lemonade

MULTIPLY = {
    "type": "object",
    "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
    "required": ["a", "b"],
}
TOOL = {
    "type": "function",
    "function": {
        "name": "multiply",
        "description": "Multiplies two integers.",
        "parameters": MULTIPLY,
    },
}
ASK = {
    "messages": [
        {"role": "user", "content": "What is 7 times 6? Use the multiply tool."}
    ],
    "temperature": 0,
    "max_tokens": 128,
}
# A unit the question doesn't name, so only the grammar puts it in the answer. Qwen3-0.6B's product
# is often wrong in this format, so only the schema is checked.
ANSWER = {
    "type": "object",
    "properties": {"product": {"type": "integer"}, "unit": {"enum": ["apples"]}},
    "required": ["product", "unit"],
    "additionalProperties": False,
}
QUESTION = {
    "messages": [
        {
            "role": "user",
            "content": "What is 7 times 6? Answer in JSON with the product and its unit.",
        }
    ],
    "temperature": 0,
    "max_tokens": 256,
}


@pytest.fixture(scope="module")
def model(pytestconfig: pytest.Config) -> str:
    return pytestconfig.getoption("--model")


def events(gateway: Lemonade, body: dict, key: str) -> list[dict]:
    """Every `data:` event of one streamed chat answer, decoded, without `[DONE]`."""
    request = gateway.request("/v1/chat/completions", {**body, "stream": True}, key=key)
    status, _, answer = gateway.send(request, timeout=600)
    assert status == 200, answer[:300]
    lines = answer.decode().splitlines()
    assert "data: [DONE]" in lines, lines[-3:]
    return [json.loads(line[6:]) for line in lines if line.startswith("data: {")]


@pytest.mark.parametrize("tool_choice", ["auto", "required"])
def test_a_tool_call_names_the_tool_with_arguments_its_schema_takes(
    gateway, model, keys, tool_choice
):
    status, chat, _ = gateway.call(
        "/v1/chat/completions",
        {"model": model, **ASK, "tools": [TOOL], "tool_choice": tool_choice},
        key=keys["finance"],
    )
    assert status == 200, chat
    choice = chat["choices"][0]
    assert choice["finish_reason"] == "tool_calls", chat
    (call,) = choice["message"]["tool_calls"]
    assert call["function"]["name"] == "multiply", chat
    arguments = json.loads(call["function"]["arguments"])
    fastjsonschema.validate(MULTIPLY, arguments)
    assert arguments["a"] * arguments["b"] == 42, arguments


def test_a_streamed_tool_calls_arguments_join_into_json_its_schema_takes(
    gateway, model, keys
):
    streamed = events(
        gateway, {"model": model, **ASK, "tools": [TOOL]}, keys["finance"]
    )
    name, arguments = "", ""
    for event in streamed:
        for choice in event["choices"]:
            for call in choice["delta"].get("tool_calls") or []:
                assert call["index"] == 0, event
                name += call.get("function", {}).get("name") or ""
                arguments += call.get("function", {}).get("arguments") or ""
    finished = [c["finish_reason"] for e in streamed for c in e["choices"]]
    assert finished[-1] == "tool_calls", streamed[-3:]
    assert name == "multiply", streamed
    called = json.loads(arguments)
    fastjsonschema.validate(MULTIPLY, called)
    assert called["a"] * called["b"] == 42, called


def test_the_messages_api_calls_a_tool_with_an_input_its_schema_takes(
    gateway, model, keys
):
    status, message, _ = gateway.call(
        "/v1/messages",
        {
            "model": model,
            **ASK,
            "tools": [
                {
                    "name": "multiply",
                    "description": "Multiplies two integers.",
                    "input_schema": MULTIPLY,
                }
            ],
        },
        key=keys["finance"],
    )
    assert status == 200, message
    assert message["stop_reason"] == "tool_use", message
    (use,) = [block for block in message["content"] if block["type"] == "tool_use"]
    assert use["name"] == "multiply", message
    fastjsonschema.validate(MULTIPLY, use["input"])
    assert use["input"]["a"] * use["input"]["b"] == 42, message


def test_a_json_schema_response_format_holds_the_answer_to_the_schema(
    gateway, model, keys
):
    status, chat, _ = gateway.call(
        "/v1/chat/completions",
        {
            "model": model,
            **QUESTION,
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "product", "schema": ANSWER, "strict": True},
            },
        },
        key=keys["finance"],
    )
    assert status == 200, chat
    assert chat["choices"][0]["finish_reason"] == "stop", chat
    fastjsonschema.validate(
        ANSWER, json.loads(chat["choices"][0]["message"]["content"])
    )


def test_a_json_object_response_format_answers_with_an_object(gateway, model, keys):
    status, chat, _ = gateway.call(
        "/v1/chat/completions",
        {"model": model, **QUESTION, "response_format": {"type": "json_object"}},
        key=keys["finance"],
    )
    assert status == 200, chat
    assert chat["choices"][0]["finish_reason"] == "stop", chat
    assert isinstance(json.loads(chat["choices"][0]["message"]["content"]), dict), chat


def test_the_messages_apis_json_schema_output_holds_the_answer_to_the_schema(
    gateway, model, keys
):
    status, message, _ = gateway.call(
        "/v1/messages",
        {
            "model": model,
            **QUESTION,
            "output_config": {"format": {"type": "json_schema", "schema": ANSWER}},
        },
        key=keys["finance"],
    )
    assert status == 200, message
    assert message["stop_reason"] == "end_turn", message
    (text,) = [block["text"] for block in message["content"] if block["type"] == "text"]
    fastjsonschema.validate(ANSWER, json.loads(text))
