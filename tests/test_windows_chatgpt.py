"""Connect ChatGPT probe (`freefall.windows_chatgpt`): exit codes and headless behavior."""

import asyncio
from types import SimpleNamespace

import pytest

from freefall import windows_chatgpt
from freefall.providers import chatgpt


class FakeClient:
    def __init__(self, pages, delay=0.0):
        self.pages = list(pages)
        self.delay = delay
        self.calls = []

    async def request(self, method, params, timeout=None):
        self.calls.append((method, params, timeout))
        if self.delay:
            await asyncio.sleep(self.delay)
        return self.pages.pop(0)


class FakeProvider:
    def __init__(self, pages=(), warm_delay=0.0, request_delay=0.0):
        self.client = FakeClient(pages, request_delay)
        self.warm_delay = warm_delay
        self.init_args = None

    async def warm(self):
        if self.warm_delay:
            await asyncio.sleep(self.warm_delay)

    async def _client(self):
        return self.client


@pytest.fixture
def close_calls(monkeypatch):
    calls = []

    async def close_all():
        calls.append(1)

    monkeypatch.setattr(chatgpt, "close_all", close_all)
    return calls


def install(monkeypatch, *, status="chatgpt", codex="C:/Codex/codex.exe", find=None, statuses=None):
    monkeypatch.setattr(chatgpt, "find_codex", find or (lambda config=None: codex))
    if statuses is not None:
        pending = iter(statuses)
        monkeypatch.setattr(chatgpt, "login_status", lambda exe: next(pending))
    else:
        monkeypatch.setattr(chatgpt, "login_status", lambda exe: status)


def install_provider(monkeypatch, provider):
    monkeypatch.setattr(
        chatgpt,
        "ChatGPTProvider",
        lambda *args, **kwargs: (setattr(provider, "init_args", (args, kwargs)), provider)[1],
    )
    return provider


@pytest.mark.parametrize(
    "pages",
    [
        [{"data": [{"model": "gpt-6.1-terra"}, {"model": "gpt-6.3-astra"}], "nextCursor": None}],
        [
            {"data": [{"model": "gpt-6.3-astra"}], "nextCursor": "next"},
            {"data": [{"model": "gpt-6.1-terra"}], "nextCursor": None},
        ],
    ],
)
def test_check_success_requires_both_models(monkeypatch, close_calls, pages):
    install(monkeypatch)
    provider = install_provider(monkeypatch, FakeProvider(pages))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 0
    assert close_calls == [1]
    assert all(call[0] == "model/list" for call in provider.client.calls)
    assert all(call[2] is not None and call[2] <= 30 for call in provider.client.calls)
    assert provider.init_args[0] == ("",)
    assert provider.init_args[1]["codex_bin"] == "C:/Codex/codex.exe"


@pytest.mark.parametrize("models", [("gpt-6.1-terra",), ("gpt-6.3-astra",), ()])
def test_check_missing_required_model_returns_4(monkeypatch, close_calls, models):
    install(monkeypatch)
    page = {"data": [{"model": m} for m in models], "nextCursor": None}
    install_provider(monkeypatch, FakeProvider([page]))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 4
    assert close_calls == [1]


@pytest.mark.parametrize("status", ["signed-out", "api-key", "unknown"])
def test_check_not_signed_in_returns_3_without_interactive_login(monkeypatch, status):
    install(monkeypatch, status=status)

    def no_run(*args, **kwargs):
        raise AssertionError("headless check must not run codex login")

    monkeypatch.setattr(windows_chatgpt.subprocess, "run", no_run)
    monkeypatch.setattr(chatgpt, "ChatGPTProvider", lambda *a, **k: pytest.fail("provider used when not signed in"))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 3


def test_check_missing_codex_returns_2(monkeypatch):
    install(monkeypatch, find=lambda config=None: None)
    monkeypatch.setattr(chatgpt, "login_status", lambda exe: pytest.fail("must not probe status"))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 2


def test_check_login_true_runs_login_for_any_non_chatgpt_status(monkeypatch, close_calls):
    install(monkeypatch, statuses=["api-key", "chatgpt"])
    runs = []

    def fake_run(argv, **kwargs):
        runs.append((argv, kwargs))
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr(windows_chatgpt.subprocess, "run", fake_run)
    monkeypatch.setattr(chatgpt, "child_env", lambda exe: {"PATH": ""})
    page = {"data": [{"model": "gpt-6.1-terra"}, {"model": "gpt-6.3-astra"}], "nextCursor": None}
    install_provider(monkeypatch, FakeProvider([page]))
    assert asyncio.run(windows_chatgpt.check(login=True)) == 0
    assert runs and runs[0][0][-2:] == ["C:/Codex/codex.exe", "login"]
    assert "start" in runs[0][0] and "/wait" in runs[0][0]


def test_check_already_signed_in_does_not_run_login(monkeypatch, close_calls):
    install(monkeypatch, status="chatgpt")

    def no_run(*args, **kwargs):
        raise AssertionError("signed-in accounts must not be sent through codex login")

    monkeypatch.setattr(windows_chatgpt.subprocess, "run", no_run)
    page = {"data": [{"model": "gpt-6.1-terra"}, {"model": "gpt-6.3-astra"}], "nextCursor": None}
    install_provider(monkeypatch, FakeProvider([page]))
    assert asyncio.run(windows_chatgpt.check(login=True)) == 0


def test_check_login_failure_returns_5_and_timeout_returns_6(monkeypatch):
    install(monkeypatch, status="signed-out")
    monkeypatch.setattr(chatgpt, "child_env", lambda exe: {"PATH": ""})
    monkeypatch.setattr(chatgpt, "ChatGPTProvider", lambda *a, **k: pytest.fail("provider used after failed login"))

    monkeypatch.setattr(windows_chatgpt.subprocess, "run", lambda *a, **k: SimpleNamespace(returncode=1))
    assert asyncio.run(windows_chatgpt.check(login=True)) == 5

    def timed_out(*a, **k):
        raise windows_chatgpt.subprocess.TimeoutExpired("codex login", 300)

    monkeypatch.setattr(windows_chatgpt.subprocess, "run", timed_out)
    assert asyncio.run(windows_chatgpt.check(login=True)) == 6


def test_check_login_that_stays_signed_out_returns_5(monkeypatch):
    install(monkeypatch, status="signed-out")
    monkeypatch.setattr(chatgpt, "child_env", lambda exe: {"PATH": ""})
    monkeypatch.setattr(windows_chatgpt.subprocess, "run", lambda *a, **k: SimpleNamespace(returncode=0))
    monkeypatch.setattr(chatgpt, "ChatGPTProvider", lambda *a, **k: pytest.fail("provider used when still signed out"))
    assert asyncio.run(windows_chatgpt.check(login=True)) == 5


def test_check_without_speech_does_not_require_astra(monkeypatch, close_calls):
    install(monkeypatch)
    page = {"data": [{"model": "gpt-6.1-terra"}], "nextCursor": None}
    install_provider(monkeypatch, FakeProvider([page]))
    assert asyncio.run(windows_chatgpt.check(login=False, require_speech=False)) == 0

    page = {"data": [{"model": "gpt-6.3-astra"}], "nextCursor": None}
    install_provider(monkeypatch, FakeProvider([page]))
    assert asyncio.run(windows_chatgpt.check(login=False, require_speech=False)) == 4


def test_cli_flags_default_noninteractive_and_opt_in_login():
    plain = windows_chatgpt._parse_args([])
    assert (plain.login, plain.no_speech) == (False, False)
    explicit = windows_chatgpt._parse_args(["--login", "--no-speech"])
    assert (explicit.login, explicit.no_speech) == (True, True)


def test_check_timeout_during_warm_returns_1(monkeypatch, close_calls):
    monkeypatch.setattr(windows_chatgpt, "CHECK_TIMEOUT_S", 0.05)
    install(monkeypatch)
    install_provider(monkeypatch, FakeProvider(warm_delay=1.0))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 1
    assert close_calls == [1]


def test_check_timeout_during_model_list_returns_1(monkeypatch, close_calls):
    monkeypatch.setattr(windows_chatgpt, "CHECK_TIMEOUT_S", 0.05)
    install(monkeypatch)
    page = {"data": [{"model": "gpt-6.1-terra"}], "nextCursor": "more"}
    install_provider(monkeypatch, FakeProvider([page], request_delay=1.0))
    assert asyncio.run(windows_chatgpt.check(login=False)) == 1
    assert close_calls == [1]
