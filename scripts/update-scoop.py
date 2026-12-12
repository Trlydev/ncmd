"""Point bucket/ncmd.json at a release: update-scoop.py <version> <sha256> <owner/repo>"""
import json
import sys
from pathlib import Path

version, sha, repo = sys.argv[1:4]
path = Path(__file__).resolve().parent.parent / "bucket" / "ncmd.json"
m = json.loads(path.read_text(encoding="utf-8"))
m["version"] = version
m["hash"] = sha
m["homepage"] = f"https://github.com/{repo}"
m["url"] = f"https://github.com/{repo}/releases/download/v{version}/ncmd.exe"
m["autoupdate"]["url"] = f"https://github.com/{repo}/releases/download/v$version/ncmd.exe"
path.write_text(json.dumps(m, indent=4, ensure_ascii=False) + "\n", encoding="utf-8")
print(f"bucket/ncmd.json -> {version} ({repo})")
