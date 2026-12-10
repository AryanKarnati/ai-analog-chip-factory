#!/usr/bin/env python3
"""Score a candidate's answers against a reference on a hidden set.

Usage:
  score_hidden_set.py --reference FILE --candidate FILE

Both files are JSON: {"items": [{"id", "top_token", "logprobs"?: {token: logprob}}]}.
Items are matched by id; only ids present in both files are scored.
  agreement   share of scored items whose top token equals the reference's
  flips       number of scored items whose top token differs (the same items, counted)
  divergence  mean KL(reference || candidate) over items that have logprobs in both files,
              on the tokens both list, each renormalised over those tokens; null when no item has logprobs
Prints {"ok", "n", "agreement", "flips", "divergence", "missing"}. ok is true when n > 0.
"""
import argparse
import json
import math
import sys
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def load_items(path: str) -> dict:
    p = Path(path)
    if not p.is_file():
        emit({"ok": False, "error": f"file not found: {path}"}, 1)
    try:
        data = json.loads(p.read_text())
    except json.JSONDecodeError as e:
        emit({"ok": False, "error": f"{path} is not JSON: {e}"}, 1)
    items = data.get("items") if isinstance(data, dict) else None
    if not isinstance(items, list):
        emit({"ok": False, "error": f"{path} must hold an object with an 'items' list"}, 1)
    return {str(it["id"]): it for it in items if isinstance(it, dict) and "id" in it}


def kl_shared(ref_lp: dict, cand_lp: dict) -> float | None:
    """KL(p || q) over the tokens both distributions list, each renormalised over that set."""
    shared = [t for t in ref_lp if t in cand_lp]
    if not shared:
        return None
    p_raw = [math.exp(ref_lp[t]) for t in shared]
    q_raw = [math.exp(cand_lp[t]) for t in shared]
    zp, zq = sum(p_raw), sum(q_raw)
    if zp <= 0 or zq <= 0:
        return None
    kl = 0.0
    for pr, qr in zip(p_raw, q_raw):
        p, q = pr / zp, qr / zq
        if p > 0:
            kl += p * math.log(p / q)
    return kl


def main() -> None:
    ap = argparse.ArgumentParser(description="Score a candidate's hidden-set answers against a reference.")
    ap.add_argument("--reference", required=True)
    ap.add_argument("--candidate", required=True)
    args = ap.parse_args()

    ref = load_items(args.reference)
    cand = load_items(args.candidate)
    shared_ids = [i for i in ref if i in cand]
    missing = len(ref) - len(shared_ids)
    if not shared_ids:
        emit({"ok": False, "n": 0, "agreement": None, "flips": None, "divergence": None,
              "missing": missing, "error": "no item ids are shared by the two files"}, 1)

    same = 0
    kls = []
    for item_id in shared_ids:
        r, c = ref[item_id], cand[item_id]
        if r.get("top_token") == c.get("top_token"):
            same += 1
        rl, cl = r.get("logprobs"), c.get("logprobs")
        if isinstance(rl, dict) and isinstance(cl, dict):
            kl = kl_shared(rl, cl)
            if kl is not None:
                kls.append(kl)

    n = len(shared_ids)
    emit({
        "ok": True,
        "n": n,
        "agreement": same / n,
        "flips": n - same,
        "divergence": (sum(kls) / len(kls)) if kls else None,
        "missing": missing,
    })


if __name__ == "__main__":
    main()
