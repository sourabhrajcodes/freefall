import asyncio
import re

import httpx

from freefall.providers import _http
from freefall.providers.base import Message
from freefall.providers.openai_compatible import OpenAICompatibleProvider


def sent_headers(monkeypatch, base_url: str) -> httpx.Headers:
    seen: list[httpx.Headers] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request.headers)
        return httpx.Response(200, text="data: [DONE]\n\n")

    async def run():
        transport = httpx.MockTransport(handler)
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(_http, "client", lambda base_url: client)
            provider = OpenAICompatibleProvider("test", None, base_url)
            [s async for s in provider.stream([Message("user", "hello")])]

    asyncio.run(run())
    return seen[0]


def test_opencode_go_sends_session_header(monkeypatch):
    headers = sent_headers(monkeypatch, "https://opencode.ai/inference/go/openai/v1")
    session = headers.get("x-opencode-session")
    assert session is not None and re.fullmatch(r"[0-9a-f]{32}", session)


def test_other_hosts_omit_session_header(monkeypatch):
    headers = sent_headers(monkeypatch, "https://api.example.com/v1")
    assert "x-opencode-session" not in headers
