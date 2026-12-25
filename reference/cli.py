"""Python reference CLI with the same contract as the Rust `glide-cli`.

    python reference/cli.py <predict|normalize|plan> '<json>'

Used by rust-anything `app record` to capture reference outputs, which
`app replay` then compares against the Rust binary.
"""

import json
import sys

sys.stdout.reconfigure(encoding="utf-8")
sys.stderr.reconfigure(encoding="utf-8")

from glide_ref import build_plan, compute_pp, normalize_counts  # noqa: E402


def main(argv):
    if len(argv) < 3:
        sys.stderr.write("usage: glide-cli <predict|normalize|plan> <json>\n")
        return 2
    cmd = argv[1]
    try:
        inp = json.loads(argv[2])
    except json.JSONDecodeError as e:
        sys.stderr.write(f"invalid json: {e}\n")
        return 2
    try:
        if cmd == "predict":
            out = compute_pp(inp)
        elif cmd == "normalize":
            out = normalize_counts(inp)
        elif cmd == "plan":
            out = build_plan(inp)
        else:
            sys.stderr.write(f"unknown command: {cmd}\n")
            return 2
    except (KeyError, TypeError, ValueError, ZeroDivisionError, OverflowError) as e:
        out = {"error": f"{type(e).__name__}: {e}"}
    sys.stdout.write(json.dumps(out, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
