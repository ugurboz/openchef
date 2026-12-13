#!/usr/bin/env python3
"""Builds crates/openchef-config/src/model_cards.json from models.dev (D-097).

models.dev (https://github.com/sst/models.dev, MIT) lists every provider's models with
their facts. OpenChef ships a small card per current model so Chef chooses with facts,
not memory. Usage:

    curl -sSfL https://models.dev/api.json -o /tmp/api.json
    python3 -I scripts/model_cards.py /tmp/api.json crates/openchef-config/src/model_cards.json

Standard library only.
"""

import json
import sys

# First-party providers first: a model id they list wins over a reseller's copy.
PROVIDERS = [
    "anthropic",
    "openai",
    "google",
    "xai",
    "deepseek",
    "moonshotai",
    "zai",
    "mistral",
    "alibaba",
    # Vendor-prefixed ids ("openai/gpt-oss-120b"), as OpenRouter-backed CLIs list them.
    "openrouter",
]
# Older models are left out; a CLI listing one still works, Chef just has no card.
SINCE = "2025-06-01"


def card(m):
    cost = m.get("cost") or {}
    limit = m.get("limit") or {}
    inputs = [i for i in (m.get("modalities") or {}).get("input", []) if i != "text"]
    out = {
        "name": m.get("name") or m["id"],
        "family": m.get("family", ""),
        "about": (m.get("description") or "").strip(),
        "context": limit.get("context", 0),
        "output": limit.get("output", 0),
        "reasoning": bool(m.get("reasoning")),
        "input": inputs,
        "released": m.get("release_date", ""),
    }
    if "input" in cost and "output" in cost:
        out["cost"] = [cost["input"], cost["output"]]
    if m.get("open_weights"):
        out["open_weights"] = True
    return out


def build(api):
    models = {}
    for provider in PROVIDERS:
        for mid, m in sorted(api.get(provider, {}).get("models", {}).items()):
            if mid in models or not m.get("tool_call"):
                continue
            if m.get("type") not in (None, "chat"):
                continue
            if (m.get("release_date") or "") < SINCE:
                continue
            models[mid] = card(m)
    return {"source": "https://models.dev/api.json", "models": models}


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: model_cards.py <api.json> <out.json>")
    with open(sys.argv[1], encoding="utf-8") as f:
        api = json.load(f)
    built = build(api)
    assert built["models"], "no models: did models.dev change its format?"
    with open(sys.argv[2], "w", encoding="utf-8") as f:
        json.dump(built, f, indent=1, ensure_ascii=False, sort_keys=True)
        f.write("\n")
    print(f"{len(built['models'])} cards")


if __name__ == "__main__":
    main()
