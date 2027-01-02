#!/usr/bin/env python3
"""A release from tag to published files, with one command (it drives
.github/workflows/release.yml, which builds the six targets, runs the golden
suite on each and publishes):

    tools/release.py 0.4.10             # what it would do, and what it finds wrong; changes nothing
    tools/release.py 0.4.10 --go        # tag the commit, push the tag, watch the workflow, check the files
    tools/release.py 0.4.10 --dry-run   # the workflow with nothing published, on the current branch

Before it tags it checks that the working tree is clean and pushed, that the
tag does not exist, that CHANGELOG.md has a `## 0.4.10` section with a
`### Summary` of three bullets and no fragment is left in changes/, and that
the compiler reports the version. After the workflow it checks that the
release is published with the six packages, their checksums and
`version.txt`. It never merges and never edits a file.
"""
import json
import re
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import changelog  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
PLATFORMS = ["linux-x86_64", "linux-arm64", "macos-arm64", "macos-x86_64", "windows-x86_64", "windows-arm64"]


def run(*cmd, check=True):
    r = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if check and r.returncode:
        sys.exit(f"{' '.join(cmd)}: {r.stderr.strip() or r.stdout.strip()}")
    return r.stdout.strip() if r.returncode == 0 else None


def problems(version):
    """What stands in the way of tagging `version`."""
    bad = []
    tag = f"v{version}"
    if run("git", "status", "--porcelain"):
        bad.append("the working tree has uncommitted changes")
    run("git", "fetch", "-q", "origin")
    head = run("git", "rev-parse", "HEAD")
    branch = run("git", "rev-parse", "--abbrev-ref", "HEAD")
    if run("git", "branch", "-r", "--contains", head, check=False) in (None, ""):
        bad.append(f"HEAD ({head[:8]}) is on no remote branch: push it first")
    if run("git", "tag", "-l", tag) or run("git", "ls-remote", "--tags", "origin", tag):
        bad.append(f"the tag {tag} exists")
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    m = re.search(r"^## " + re.escape(version) + r"\b.*?$(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        bad.append(f"CHANGELOG.md has no `## {version}` section (gather the fragments and rename Unreleased in a commit first)")
    bad += [e for e in changelog.check_summary(text) if version in e]
    left = [p.name for p in (ROOT / "changes").glob("*.md") if p.name != "README.md"]
    if left:
        bad.append(f"{len(left)} changelog fragment(s) not gathered in changes/")
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    cv = re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M)
    if not cv or cv.group(1) != version:
        bad.append(f"Cargo.toml says version {cv.group(1) if cv else '?'}, not {version}")
    return bad, branch, head


def latest_run(workflow, since):
    out = run("gh", "run", "list", "--workflow", workflow, "--limit", "5", "--json", "databaseId,createdAt,status,conclusion,headBranch")
    for r in json.loads(out):
        if r["createdAt"] >= since:
            return r
    return None


def watch(workflow, since):
    """Wait (sleeping between checks) for the run started after `since`."""
    r = None
    for _ in range(30):
        r = latest_run(workflow, since)
        if r:
            break
        time.sleep(20)
    if not r:
        sys.exit("the release workflow did not start")
    print(f"release workflow run {r['databaseId']}")
    while True:
        out = run("gh", "run", "view", str(r["databaseId"]), "--json", "status,conclusion")
        st = json.loads(out)
        if st["status"] == "completed":
            if st["conclusion"] != "success":
                sys.exit(f"the release workflow ended {st['conclusion']}: gh run view {r['databaseId']} --log-failed")
            return r["databaseId"]
        time.sleep(120)


def check_published(version):
    tag = f"v{version}"
    out = run("gh", "release", "view", tag, "--json", "assets,isDraft,isPrerelease")
    info = json.loads(out)
    names = [a["name"] for a in info["assets"]]
    bad = [f"release {tag} is still a draft"] if info["isDraft"] else []
    for p in PLATFORMS:
        if not any(n.startswith(f"mimic-{version}-{p}.") for n in names):
            bad.append(f"no package for {p}")
    for n in ("SHA256SUMS", "version.txt"):
        if n not in names:
            bad.append(f"no {n}")
    return bad


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    flags = {a for a in sys.argv[1:] if a.startswith("--")}
    if len(args) != 1 or not re.fullmatch(r"\d+\.\d+\.\d+", args[0]) or flags - {"--go", "--dry-run"}:
        sys.exit(__doc__)
    version = args[0]
    tag = f"v{version}"
    if "--dry-run" in flags:
        branch = run("git", "rev-parse", "--abbrev-ref", "HEAD")
        since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        run("gh", "workflow", "run", "release.yml", "--ref", branch, "-f", f"tag={branch}", "-f", "publish=false", "-f", f"version={version}-dry.{int(time.time()) % 100000}")
        print(f"dry run of {branch} started (nothing is published)")
        watch("release.yml", since)
        print("dry run passed")
        return
    bad, branch, head = problems(version)
    print(f"release {tag} from {branch} ({head[:8]})")
    for b in bad:
        print(f"  not ready: {b}")
    if bad:
        sys.exit(1)
    if "--go" not in flags:
        print(f"ready: `tools/release.py {version} --go` tags {head[:8]} as {tag}, pushes it and watches the release workflow")
        return
    since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    run("git", "tag", "-a", tag, "-m", f"Mimic {version}")
    run("git", "push", "origin", tag)
    watch("release.yml", since)
    bad = check_published(version)
    if bad:
        sys.exit("published, but: " + "; ".join(bad))
    print(f"{tag} is published with {len(PLATFORMS)} packages, SHA256SUMS and version.txt")


if __name__ == "__main__":
    main()
