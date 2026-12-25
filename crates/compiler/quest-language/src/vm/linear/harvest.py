"""PROTOTYPE, throwaway. Collect OpenQASM programs from this repository's tests, examples and docs."""
import hashlib, pathlib, re, subprocess, sys

out = pathlib.Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
files = subprocess.run(["git", "ls-files", "*.rs", "*.md", "*.qasm"], capture_output=True, text=True).stdout.split()
seen = {}

def add(text, source):
    text = text.strip()
    if not re.search(r"\bqubit\b", text) or len(text) < 8: return
    if "{{" in text and "}}" in text and "format" in source: text = text.replace("{{", "{").replace("}}", "}")
    text = re.sub(r'include\s+"stdgates\.inc"\s*;', "", text)
    seen.setdefault(re.sub(r"\s+", " ", text), (text, source))

def unescape(s):
    s = re.sub(r"\\\n\s*", "", s)
    return s.replace('\\"', '"').replace("\\n", "\n").replace("\\t", "\t").replace("\\\\", "\\")

def braces(s, i):
    depth = 0
    for j in range(i, len(s)):
        depth += (s[j] == "{") - (s[j] == "}")
        if depth == 0: return s[i + 1:j]

def capture(m):
    v = re.match(r"\s*(-?[\d.]+)", m[1])
    return v[1].rstrip(".") if v else "0.375"

for f in files:
    if "/vm/linear/" in f: continue
    s = open(f, errors="ignore").read()
    if f.endswith(".qasm"): add(s, f); continue
    if f.endswith(".rs"):
        for m in re.finditer(r'r(#+)"(.*?)"\1', s, re.S): add(m[2], f)
        for m in re.finditer(r'(format!\(\s*)?"((?:[^"\\]|\\.|\\\n)*)"', s, re.S):
            add(unescape(m[2]), f + (" format" if m[1] else ""))
    for m in re.finditer(r"circuit!\s*\{", s):
        body = braces(s, m.end() - 1)
        if body: add(re.sub(r"\$\{([^}]*)\}", capture, body), f)
    if f.endswith(".md"):
        for m in re.finditer(r"```(?:openqasm|qasm)?\n(.*?)```", s, re.S): add(m[1], f)
for key, (text, source) in seen.items():
    stem = re.sub(r"[^a-z0-9]+", "_", pathlib.Path(source.split()[0]).stem.lower())
    (out / f"{stem}_{hashlib.sha1(key.encode()).hexdigest()[:6]}.qasm").write_text(text)
print(len(seen), "candidate programs")
