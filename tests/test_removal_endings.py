"""How the engine-removal test judges each answer of the removed engine's key: whole, or refused only as the gateway
refuses a request whose engine is going or gone."""

from conftest import ended_as_a_removal_allows

REMOVING = 100.0


def answer(started: float, status: int, code: str | None, whole: bool = False) -> dict:
    """An answer as `long_answer` gives it, with when it was asked.

    Args:
        started: When it was asked.
        status: Its HTTP status.
        code: The gateway's error code, if it refused it.
        whole: Whether it ended whole.

    Returns:
        The answer.
    """
    return {
        "status": status,
        "code": code,
        "whole": whole,
        "ended": started + 1,
        "started": started,
    }


def test_a_whole_answer_ends_as_a_removal_allows():
    assert ended_as_a_removal_allows(
        answer(REMOVING - 1, 200, None, whole=True), REMOVING
    )
    assert ended_as_a_removal_allows(
        answer(REMOVING + 1, 200, None, whole=True), REMOVING
    )


def test_a_request_asked_as_its_engine_goes_may_be_refused_as_not_ready_or_with_no_engine_for_its_tags():
    assert ended_as_a_removal_allows(answer(REMOVING + 1, 503, "not_ready"), REMOVING)
    assert ended_as_a_removal_allows(
        answer(REMOVING + 1, 403, "no_deployment_for_label"), REMOVING
    )


def test_a_failure_of_its_engine_doesnt_pass_as_the_removal():
    assert not ended_as_a_removal_allows(
        answer(REMOVING + 1, 502, "engine_unreachable"), REMOVING
    )
    assert not ended_as_a_removal_allows(
        answer(REMOVING + 1, 502, "engine_timeout"), REMOVING
    )


def test_an_answer_cut_short_doesnt_pass_as_a_refusal():
    # A removal isn't a revocation, so an answer the engine started must finish.
    assert not ended_as_a_removal_allows(
        answer(REMOVING + 1, 403, "unknown_deployment"), REMOVING
    )
    assert not ended_as_a_removal_allows(
        answer(REMOVING + 1, 403, "request_cut"), REMOVING
    )
    assert not ended_as_a_removal_allows(answer(REMOVING + 1, 200, None), REMOVING)


def test_an_answer_asked_before_the_removal_ends_whole():
    assert not ended_as_a_removal_allows(
        answer(REMOVING - 1, 403, "no_deployment_for_label"), REMOVING
    )
