"""Make a reproducible directory layout without profiles, tests or secrets."""
from pathlib import Path
import sys,tarfile,hashlib,io,tomllib
root=Path(__file__).resolve().parents[1]
binary=Path(sys.argv[1]).resolve()
head=binary.read_bytes()[:20]
if head[:4]!=b'\x7fELF' or head[18:20]!=b'\xb7\x00':
    raise SystemExit('expected Linux ARM64 ELF')
audio=root/'vendor/voice-core/audio'
out=root/'dist'
out.mkdir(exist_ok=True)
version=tomllib.loads((root/'Cargo.toml').read_text(encoding='utf-8'))['package']['version']
name=f"hotcat-{version}-linux-arm64"
files=[binary,audio/'campplus.onnx',root/'README.md',root/'GUIDE.md',root/'ARCHITECTURE.md',root/'CHANGELOG.md',root/'hotcat.svg',root/'LICENSE',root/'deploy/hotcat.service',audio/'SOURCES.txt',*sorted(audio.glob('*LICENSE*'))]
with tarfile.open(out/(name+'.tar.gz'),'w:gz',compresslevel=5) as t:
    hashes=[]
    for path in files:
        data=path.read_bytes()
        file=tarfile.TarInfo(name+'/'+path.name)
        file.size=len(data)
        file.mode=0o755 if path==binary else 0o644
        file.mtime=int(path.stat().st_mtime)
        t.addfile(file,io.BytesIO(data))
        hashes.append(hashlib.sha256(data).hexdigest()+'  '+path.name)
    body=('\n'.join(hashes)+'\n').encode()
    file=tarfile.TarInfo(name+'/SHA256SUMS')
    file.size=len(body)
    t.addfile(file,io.BytesIO(body))
print(out/(name+'.tar.gz'))
