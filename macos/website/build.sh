#!/bin/bash
# Keep the Pages root and its existing technical documentation intact.
set -euo pipefail
cd "$(dirname "$0")"
rip="${RIP:-../../rip}"
out="../docs/site"
mkdir -p "$out"
cp "$rip/dist/@rip/"{rip,tailwind}.min.js "$out/"
cp "$rip/LICENSE" "$out/rip-license.txt"
python3 - "$out/bundle.json" <<'PY'
import hashlib, json, sys
from pathlib import Path
root = Path('app')
listing = sorted((p.relative_to(root).as_posix(), p.read_text(encoding='utf-8'))
                 for p in root.rglob('*.rip'))
digest = hashlib.sha256(json.dumps(listing).encode()).hexdigest()[:6]
Path(sys.argv[1]).write_text(json.dumps(dict(hash=digest, list=listing), ensure_ascii=False)+'\n', encoding='utf-8')
PY
