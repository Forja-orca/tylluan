"""The TEB report says who really answered, and publishing never falls back."""

import importlib.util
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "benchmarks" / "teb" / "teb_orchestrator.py"
spec = importlib.util.spec_from_file_location("teb_orchestrator", SCRIPT)
teb = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = teb
spec.loader.exec_module(teb)

CLOSED = "http://127.0.0.1:1/v1/chat/completions"


@pytest.fixture(autouse=True)
def no_endpoint_override(monkeypatch):
    monkeypatch.delenv("TEB_LLM_ENDPOINT", raising=False)


class Stub(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        body = json.dumps({"choices": [{"message": {"content": "hi"}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


@pytest.fixture
def llm_url():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}/v1/chat/completions"
    server.shutdown()


def test_a_fallback_is_labelled_as_simulation():
    client = teb.LlmClient(provider_type="auto", endpoint_url=CLOSED, timeout=2)
    client.generate("system", "question")
    assert client.effective_provider() == "heuristic"
    assert client.evaluation_mode() == "heuristic_simulation"
    assert "NOT a real agent" in teb.report_title(client.evaluation_mode())


def test_a_real_answer_is_labelled_as_real(llm_url):
    client = teb.LlmClient(provider_type="auto", endpoint_url=llm_url, publish=True)
    assert client.generate("system", "question")[0] == "hi"
    assert client.effective_provider() == "http"
    assert client.evaluation_mode() == "real_agent_evaluation"


def test_publishing_fails_instead_of_falling_back():
    for provider in ("auto", "http"):
        client = teb.LlmClient(provider_type=provider, endpoint_url=CLOSED, timeout=2, publish=True)
        with pytest.raises(RuntimeError):
            client.generate("system", "question")
        assert client.calls["heuristic"] == 0
    with pytest.raises(ValueError):
        teb.LlmClient(provider_type="heuristic", publish=True)


def test_failed_calls_make_a_real_run_incomplete(llm_url):
    client = teb.LlmClient(provider_type="http", endpoint_url=llm_url, timeout=2)
    client.generate("system", "question")
    client.endpoint_url = CLOSED
    client.generate("system", "question")
    assert client.evaluation_mode() == "real_agent_incomplete"


def test_report_links_are_relative():
    link = teb.relative_link(teb.RESULTS_FILE, teb.REPORT_FILE)
    assert link == "[`pilot_results.json`](pilot_results.json)"
    assert "file:" not in SCRIPT.read_text(encoding="utf-8")
