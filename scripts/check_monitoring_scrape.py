#!/usr/bin/env python3
"""Check all enabled OutisCloud Prometheus scrape targets after deployment."""

import argparse
import json
import time
from urllib.error import URLError
from urllib.request import urlopen


def check(base):
    with urlopen(f"{base.rstrip('/')}/api/v1/targets?state=active", timeout=3) as response:
        payload = json.load(response)
    if payload.get("status") != "success":
        return ["Prometheus did not return active scrape targets"]
    failures = []
    targets = payload["data"]["activeTargets"]
    for job in ("prometheus", "control-api", "hickory-dns"):
        matches = [target for target in targets if target["labels"].get("job") == job]
        if not matches:
            failures.append(f"{job} has no active scrape target")
        elif any(target["health"] != "up" for target in matches):
            failures.append(f"{job} has an unhealthy scrape target")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:9090")
    parser.add_argument("--timeout", type=int, default=45)
    args = parser.parse_args()
    if args.timeout < 0:
        parser.error("--timeout must be nonnegative")
    deadline = time.monotonic() + args.timeout
    while True:
        try:
            failures = check(args.url)
        except (URLError, OSError, ValueError, KeyError) as error:
            failures = [f"Prometheus API unavailable ({type(error).__name__})"]
        if not failures:
            print("Prometheus, control-api and hickory-dns scrape targets are up")
            return 0
        if time.monotonic() >= deadline:
            for failure in failures:
                print(failure)
            return 1
        time.sleep(1)


if __name__ == "__main__":
    raise SystemExit(main())
