"""Measure one patrol from consecutive settled `schedule show` snapshots."""

import argparse
import json
from pathlib import Path


def measure(paths):
    seen = set()
    rows = []
    attempts = requests = tokens = observations = 0
    identity = None
    for number, path in enumerate(paths, 1):
        snapshot = json.loads(path.read_text(encoding="utf-8"))
        patrol = snapshot["id"], snapshot["session"]
        if identity is not None and patrol != identity:
            raise ValueError(f"{path} belongs to a different patrol or parent")
        identity = patrol
        team = snapshot["team"]
        cycle = team["cycles"][0]
        if (
            team["pending"] is not None
            or team["cycles_completed"] != number
            or cycle["number"] != number
            or cycle["first_attempt"] != attempts + 1
            or cycle["last_attempt"] != snapshot["attempts"]
        ):
            raise ValueError(f"{path} must show settlement of cycle {number}")
        claims = []
        for key, item in team["board"].items():
            # Verified probes appear on the board but have no initial survey.
            surveyed = team["sources"][key]["survey_domains"]
            if surveyed == 0:
                continue
            if surveyed != len(item["claims"]):
                raise ValueError(f"{path} has ambiguous survey evidence")
            for claim in item["claims"]:
                fact = claim["finding"]
                claims.append((claim["domain"], fact["key"], fact["summary"], fact["url"]))
        if len(claims) != cycle["sources"]["observations"]:
            raise ValueError(f"{path} has incomplete survey evidence")
        usage = cycle["usage"]
        requests += usage["requests"]
        tokens += usage["tokens"]
        if requests != team["usage"]["requests"] or tokens != team["usage"]["tokens"]:
            raise ValueError(f"{path} does not reconcile with earlier usage")
        observations += len(claims)
        rows.append({
            "cycle": number,
            "attempts": snapshot["attempts"] - attempts,
            "survey_observations": len(claims),
            "seen_in_prior_cycles": sum(claim in seen for claim in claims),
            "changed_keys": len(cycle["changed"]),
            "has_report": bool(cycle["report"]),
            "requests": usage["requests"],
            "tokens": usage["tokens"],
        })
        attempts = snapshot["attempts"]
        seen.update(claims)

    if not rows:
        raise ValueError("at least one settled cycle is required")
    repeats = sum(row["seen_in_prior_cycles"] for row in rows)
    strategy = team.get("strategy")
    evolution = strategy and strategy.get("evolution")
    result = {
        "cycles": rows,
        "attempts": attempts,
        "survey_observations": observations,
        "seen_in_prior_cycles": repeats,
        "repeat_fraction": repeats / observations if observations else None,
        "changed_keys": sum(row["changed_keys"] for row in rows),
        "usage": team["usage"],
        "revised_milestones": evolution["summary"] if evolution else None,
    }
    # Each deferred deadline retains the last settled cycle. The final
    # snapshot already counts all of them, including earlier deferrals.
    watch = team.get("watch")
    if watch is not None:
        result["watch"] = {
            "checks": watch["checks"],
            "total_deferrals": watch["total_deferrals"],
        }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("snapshots", type=Path, nargs="+", help="in order from cycle 1")
    args = parser.parse_args()
    try:
        result = measure(args.snapshots)
    except (OSError, ValueError, IndexError, KeyError, TypeError, AttributeError) as error:
        parser.error(f"invalid trial data: {error}")
    print(json.dumps(result, indent=2))
