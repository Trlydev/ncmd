"""Point bucket/ncmd.json at a release: update-scoop.py <version> <sha256 x64> <sha256 arm64> <owner/repo>"""
import json
import sys
from pathlib import Path

version, sha64, sha_arm, repo = sys.argv[1:5]
path = Path(__file__).resolve().parent.parent / "bucket" / "ncmd.json"
m = json.loads(path.read_text(encoding="utf-8"))
base = f"https://github.com/{repo}/releases/download"
m["version"] = version
m["homepage"] = f"https://github.com/{repo}"
for k in ("url", "hash"):
    m.pop(k, None)
# Scoop picks the file for the PC's CPU
m["architecture"] = {
    "64bit": {"url": f"{base}/v{version}/ncmd.exe", "hash": sha64},
    "arm64": {"url": f"{base}/v{version}/ncmd-arm64.exe#/ncmd.exe", "hash": sha_arm},
}
m["autoupdate"] = {
    "architecture": {
        "64bit": {"url": f"{base}/v$version/ncmd.exe"},
        "arm64": {"url": f"{base}/v$version/ncmd-arm64.exe#/ncmd.exe"},
    }
}
# keep "bin" / scripts in a fixed order after the download fields
order = ["version", "description", "homepage", "license", "architecture", "bin", "post_install", "pre_uninstall", "notes", "checkver", "autoupdate"]
m = {k: m[k] for k in order if k in m} | {k: v for k, v in m.items() if k not in order}
path.write_text(json.dumps(m, indent=4, ensure_ascii=False) + "\n", encoding="utf-8")
print(f"bucket/ncmd.json -> {version} ({repo})")
