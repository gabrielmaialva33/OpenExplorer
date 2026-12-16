#!/usr/bin/env python3
"""Stateless code-health checker and scanner for Open Explorer (Python 3 stdlib).

  python .agents/skills/code-health/scripts/code_health.py check [--base REF] [--strict]
  python .agents/skills/code-health/scripts/code_health.py scan [--top N]

Checks:
  (a) 10+ line normalized clones across crates/**/*.rs
  (b) Oversized Rust files (>150 KB) and huge functions (>140 lines)
  (c) Missing or unused i18n keys and placeholder/catalog parity (crates/i18n/locales/)
  (d) Bare-LF line endings on changed or tracked text files (respecting .gitattributes)
"""

from __future__ import annotations

import argparse
import collections
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

OVERSIZED_BYTES = 150 * 1024
HUGE_FN_LINES = 140
MIN_CLONE_LINES = 10
PLURAL_FORMS = ("zero", "one", "two", "few", "many", "other")
LF_ALLOWED_PATTERNS = (
    re.compile(r"^tools/[^/]+\.sh$"),
    re.compile(r"^bench/[^/]+\.sh$"),
    re.compile(r"^\.github/mac-check/[^/]+\.sh$"),
    re.compile(r"(^|/)Cargo\.lock$"),
)
BINARY_EXTS = {
    ".png", ".jpg", ".jpeg", ".gif", ".ico", ".webp", ".avif", ".bmp",
    ".exe", ".dll", ".pdb", ".lib", ".a", ".so", ".dylib",
    ".zip", ".tar", ".gz", ".7z", ".pdf", ".woff", ".woff2", ".ttf", ".otf",
    ".bin", ".dat", ".sqlite", ".db",
}
MACRO_KEY_RE = re.compile(r'\b(?:t|tr|tn|key)!\s*\(\s*"([a-z0-9_]+\.[a-z0-9_.]+)"', re.MULTILINE)
DOTTED_STR_RE = re.compile(r'"([a-z0-9_]+\.[a-z0-9_.]+)"')
PLACEHOLDER_RE = re.compile(r"\{\{([a-zA-Z0-9_]+)\}\}")
FN_DECL_RE = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:const\s+|async\s+|unsafe\s+|extern(?:\s+\"[^\"]*\")?\s+)*fn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)


def repo_root() -> Path:
    for cwd in (Path.cwd(), Path(__file__).resolve().parent):
        res = subprocess.run(
            ["git", "-C", str(cwd), "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
        )
        if res.returncode == 0 and res.stdout.strip():
            return Path(res.stdout.strip())
    return Path.cwd()


def git_lines(root: Path, *args: str) -> list[str]:
    res = subprocess.run(
        ["git", "-C", str(root), "-c", "core.quotepath=false"] + list(args),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if res.returncode != 0:
        return []
    return [line for line in res.stdout.splitlines() if line.strip()]


def git_bytes(root: Path, *args: str) -> bytes | None:
    res = subprocess.run(
        ["git", "-C", str(root)] + list(args),
        capture_output=True,
    )
    if res.returncode != 0:
        return None
    return res.stdout


def plural_base(key: str) -> str:
    head, _, form = key.rpartition(".")
    return head if head and form in PLURAL_FORMS else key


def is_lf_allowed(rel: str) -> bool:
    rel = rel.replace("\\", "/")
    return any(pat.match(rel) for pat in LF_ALLOWED_PATTERNS)


def is_binary_file(path: Path, data: bytes) -> bool:
    if path.suffix.lower() in BINARY_EXTS:
        return True
    return b"\x00" in data[:8192]


def check_crlf(root: Path, rel_paths: list[str]) -> list[str]:
    issues: list[str] = []
    for rel in sorted(set(rel_paths)):
        rel_posix = rel.replace("\\", "/")
        if is_lf_allowed(rel_posix):
            continue
        p = root / rel_posix
        if not p.is_file():
            continue
        data = p.read_bytes()
        if is_binary_file(p, data):
            continue
        crlf = data.count(b"\r\n")
        bare = data.count(b"\n") - crlf
        if bare > 0:
            lines = []
            for idx, raw_line in enumerate(data.split(b"\n")[:-1], 1):
                if not raw_line.endswith(b"\r"):
                    lines.append(str(idx))
                    if len(lines) >= 6:
                        break
            kind = "mixed endings" if crlf else "LF-only"
            issues.append(f"{rel_posix}: {bare} bare-LF line(s) ({kind}, first at {', '.join(lines)})")
    return issues


def list_rust_files(root: Path) -> list[Path]:
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return []
    out: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(crates_dir):
        dirnames[:] = [d for d in dirnames if d != "target" and not d.startswith(".")]
        for fn in filenames:
            if fn.endswith(".rs"):
                out.append(Path(dirpath) / fn)
    return sorted(out)


def strip_rust_comments_and_strings(line: str, in_block_comment: bool) -> tuple[str, bool]:
    """Strip Rust comments and normalize string/numeric literals for clone & brace parsing."""
    out: list[str] = []
    i = 0
    n = len(line)
    while i < n:
        if in_block_comment:
            end = line.find("*/", i)
            if end == -1:
                return "".join(out), True
            i = end + 2
            in_block_comment = False
            continue
        ch = line[i]
        if ch == "/" and i + 1 < n:
            nxt = line[i + 1]
            if nxt == "/":
                break
            if nxt == "*":
                in_block_comment = True
                i += 2
                continue
        if ch == '"':
            j = i + 1
            while j < n:
                if line[j] == "\\":
                    j += 2
                    continue
                if line[j] == '"':
                    j += 1
                    break
                j += 1
            out.append('"S"')
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out), in_block_comment


def normalize_rust_lines(text: str) -> list[tuple[int, str]]:
    """Return list of (1-based line_no, normalized_line) for non-trivial Rust lines."""
    result: list[tuple[int, str]] = []
    in_block = False
    for idx, raw in enumerate(text.splitlines(), 1):
        cleaned, in_block = strip_rust_comments_and_strings(raw, in_block)
        norm = " ".join(cleaned.split())
        if not norm:
            continue
        # Skip pure import/module lines and pure delimiter lines so they don't seed fake clones
        if norm in ("{", "}", "};", ");", "],", "),", "else {"):
            continue
        if norm.startswith(("use ", "pub use ", "mod ", "pub mod ")):
            continue
        norm = re.sub(r"\b\d+(?:_\d+)*(?:\.\d+)?\b", "0", norm)
        result.append((idx, norm))
    return result


def find_clones(
    root: Path,
    rust_files: list[Path],
    min_lines: int = MIN_CLONE_LINES,
) -> list[dict[str, object]]:
    file_entries: dict[str, list[tuple[int, str]]] = {}
    windows: dict[bytes, list[tuple[str, int]]] = collections.defaultdict(list)

    for path in rust_files:
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8", errors="replace")
        normed = normalize_rust_lines(text)
        file_entries[rel] = normed
        if len(normed) < min_lines:
            continue
        lines_only = [s for _, s in normed]
        for start in range(len(lines_only) - min_lines + 1):
            chunk = "\n".join(lines_only[start : start + min_lines])
            # Ignore blocks with too little substance (e.g. repeated struct fields or match arms of 1 token)
            if len(chunk) < 180:
                continue
            digest = hashlib.blake2b(chunk.encode("utf-8"), digest_size=12).digest()
            windows[digest].append((rel, start))

    # Deduplicate overlapping windows by keeping maximal spans per clone family
    visited: set[tuple[str, int]] = set()
    families: list[dict[str, object]] = []

    for digest, occs in windows.items():
        if len(occs) < 2:
            continue
        # Require at least 2 non-overlapping occurrences
        unique_files_or_spans: list[tuple[str, int]] = []
        for rel, pos in occs:
            if any(r == rel and abs(p - pos) < min_lines for r, p in unique_files_or_spans):
                continue
            if (rel, pos) in visited:
                continue
            unique_files_or_spans.append((rel, pos))
        if len(unique_files_or_spans) < 2:
            continue

        # Extend length while all occurrences still match
        ext = min_lines
        while True:
            next_lines = set()
            can_extend = True
            for rel, pos in unique_files_or_spans:
                arr = file_entries[rel]
                if pos + ext >= len(arr):
                    can_extend = False
                    break
                next_lines.add(arr[pos + ext][1])
                if len(next_lines) > 1:
                    can_extend = False
                    break
            if not can_extend:
                break
            ext += 1

        spans = []
        for rel, pos in unique_files_or_spans:
            for offset in range(ext - min_lines + 1):
                visited.add((rel, pos + offset))
            arr = file_entries[rel]
            start_line = arr[pos][0]
            end_line = arr[pos + ext - 1][0]
            spans.append({"file": rel, "start": start_line, "end": end_line})

        sample = file_entries[unique_files_or_spans[0][0]][unique_files_or_spans[0][1]][1]
        families.append({
            "norm_lines": ext,
            "occurrences": len(spans),
            "score": ext * len(spans),
            "sample": sample[:80],
            "spans": spans,
        })

    families.sort(key=lambda f: (-int(f["score"]), -int(f["norm_lines"])))
    return families


def find_long_functions(root: Path, path: Path, min_lines: int = HUGE_FN_LINES) -> list[dict[str, object]]:
    rel = path.relative_to(root).as_posix()
    lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    results: list[dict[str, object]] = []
    in_block = False
    i = 0
    n = len(lines)
    while i < n:
        m = FN_DECL_RE.match(lines[i])
        if not m:
            _, in_block = strip_rust_comments_and_strings(lines[i], in_block)
            i += 1
            continue
        fn_name = m.group(1)
        start_line = i + 1
        depth = 0
        opened = False
        j = i
        local_block = in_block
        while j < n:
            cleaned, local_block = strip_rust_comments_and_strings(lines[j], local_block)
            # Signature ended in ';' (trait/extern decl) before '{'
            if not opened and ";" in cleaned and "{" not in cleaned:
                break
            for ch in cleaned:
                if ch == "{":
                    depth += 1
                    opened = True
                elif ch == "}":
                    depth -= 1
            if opened and depth <= 0:
                length = (j + 1) - start_line + 1
                if length > min_lines:
                    results.append({
                        "file": rel,
                        "name": fn_name,
                        "start": start_line,
                        "end": j + 1,
                        "lines": length,
                    })
                break
            j += 1
        in_block = False
        _, in_block = strip_rust_comments_and_strings(lines[i], False)
        i += 1
    return results


def check_i18n(root: Path, rust_files: list[Path]) -> dict[str, object]:
    locales_dir = root / "crates" / "i18n" / "locales"
    locales_json = locales_dir / "locales.json"
    result: dict[str, object] = {"errors": [], "warnings": [], "unused_keys": []}
    errors: list[str] = result["errors"]  # type: ignore[assignment]
    warnings: list[str] = result["warnings"]  # type: ignore[assignment]

    if not locales_json.is_file():
        errors.append("missing crates/i18n/locales/locales.json")
        return result

    try:
        locale_ids = [entry["id"] for entry in json.loads(locales_json.read_text(encoding="utf-8"))["locales"]]
    except Exception as exc:
        errors.append(f"invalid locales.json: {exc}")
        return result

    if "en" not in locale_ids:
        locale_ids.insert(0, "en")

    catalogs: dict[str, dict[str, str]] = {}
    base_sets: dict[str, set[str]] = {}
    for lid in locale_ids:
        cat_path = locales_dir / "app" / f"{lid}.json"
        if not cat_path.is_file():
            errors.append(f"missing catalog crates/i18n/locales/app/{lid}.json")
            continue
        raw = cat_path.read_bytes()
        if raw.startswith(b"\xef\xbb\xbf"):
            errors.append(f"crates/i18n/locales/app/{lid}.json has UTF-8 BOM")
        try:
            data = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            errors.append(f"invalid JSON in app/{lid}.json: {exc}")
            continue
        keys = list(data.keys())
        if keys != sorted(keys):
            warnings.append(f"crates/i18n/locales/app/{lid}.json keys are not sorted")
        catalogs[lid] = data
        base_sets[lid] = {plural_base(k) for k in keys}

    if "en" not in catalogs:
        return result

    en_keys = catalogs["en"]
    en_bases = base_sets["en"]

    for lid, cat in catalogs.items():
        if lid == "en":
            continue
        missing = sorted(en_bases - base_sets[lid])
        extra = sorted(base_sets[lid] - en_bases)
        if missing:
            errors.append(f"app/{lid}.json missing {len(missing)} key(s) from en.json: {', '.join(missing[:8])}")
        if extra:
            errors.append(f"app/{lid}.json has {len(extra)} extra key(s) absent from en.json: {', '.join(extra[:8])}")
        # Check placeholder parity for exact matching keys
        for k, val in cat.items():
            if k in en_keys:
                en_ph = set(PLACEHOLDER_RE.findall(en_keys[k]))
                loc_ph = set(PLACEHOLDER_RE.findall(val))
                if en_ph != loc_ph:
                    errors.append(f"app/{lid}.json key '{k}' placeholders {sorted(loc_ph)} != en.json {sorted(en_ph)}")

    # Scan crates/**/*.rs for macro usages and dotted string literals
    macro_keys: set[str] = set()
    literal_strings: set[str] = set()
    missing_refs: list[str] = []
    for path in rust_files:
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8", errors="replace")
        for m in MACRO_KEY_RE.finditer(text):
            k = m.group(1)
            macro_keys.add(k)
            if k not in en_keys and k not in en_bases:
                missing_refs.append(f"{rel}: macro key '{k}' missing from en.json")
        for m in DOTTED_STR_RE.finditer(text):
            literal_strings.add(m.group(1))

    if missing_refs:
        errors.extend(missing_refs[:15])

    referenced_bases = {plural_base(k) for k in (macro_keys | literal_strings)}
    unused = sorted(en_bases - referenced_bases)
    result["unused_keys"] = unused
    result["total_en_keys"] = len(en_keys)
    result["total_en_bases"] = len(en_bases)
    return result


def changed_files(root: Path, base: str | None) -> tuple[list[str], dict[str, str]]:
    """Return (all_changed_rel_paths, status_by_rel_path)."""
    statuses: dict[str, str] = {}
    if base:
        for line in git_lines(root, "diff", "--name-status", base):
            parts = line.split("\t")
            status = parts[0]
            path = parts[-1].replace("\\", "/")
            statuses[path] = status
    else:
        for line in git_lines(root, "diff", "--name-status", "HEAD"):
            parts = line.split("\t")
            statuses[parts[-1].replace("\\", "/")] = parts[0]

    for line in git_lines(root, "ls-files", "--others", "--exclude-standard"):
        rel = line.replace("\\", "/")
        statuses.setdefault(rel, "A")

    return sorted(statuses.keys()), statuses


def cmd_check(root: Path, base: str | None, strict: bool) -> int:
    changed, statuses = changed_files(root, base)
    if not changed:
        print("code_health check: clean (no changed or untracked files)")
        return 0

    errors: list[str] = []
    warnings: list[str] = []

    # (d) Bare-LF detection on changed files
    lf_issues = check_crlf(root, changed)
    errors.extend(f"[crlf] {x}" for x in lf_issues)

    # (b) Oversized file growth & huge >140-line functions on changed .rs files
    changed_rs = [
        root / rel
        for rel in changed
        if rel.startswith("crates/") and rel.endswith(".rs") and (root / rel).is_file()
    ]
    base_ref = base or "HEAD"
    for p in changed_rs:
        rel = p.relative_to(root).as_posix()
        cur_size = p.stat().st_size
        st = statuses.get(rel, "M")
        if cur_size > OVERSIZED_BYTES:
            if st.startswith("A"):
                errors.append(f"[size] new file {rel} is {cur_size // 1024} KB (> 150 KB)")
            else:
                old_bytes = git_bytes(root, "show", f"{base_ref}:{rel}")
                old_size = len(old_bytes) if old_bytes is not None else 0
                if cur_size > old_size:
                    delta_kb = (cur_size - old_size) / 1024.0
                    msg = f"[size] oversized {rel} ({cur_size // 1024} KB > 150 KB) grew by +{delta_kb:.1f} KB"
                    (errors if strict else warnings).append(msg)
        for fn in find_long_functions(root, p):
            warnings.append(
                f"[huge-fn] {fn['file']}:{fn['start']}-{fn['end']} fn {fn['name']} ({fn['lines']} lines > {HUGE_FN_LINES})"
            )

    all_rs = list_rust_files(root)

    # (a) 10+ line clones touching changed .rs files
    if changed_rs:
        changed_set = {p.relative_to(root).as_posix() for p in changed_rs}
        clones = find_clones(root, all_rs)
        for fam in clones:
            spans = fam["spans"]  # type: ignore[assignment]
            if any(s["file"] in changed_set for s in spans):
                locs = ", ".join(f"{s['file']}:{s['start']}-{s['end']}" for s in spans[:4])
                warnings.append(
                    f"[clone] {fam['norm_lines']} normalized lines x{fam['occurrences']} ({locs})"
                )

    # (c) i18n check (always verify catalog parity + macro refs if crates/ touched)
    if any(rel.startswith("crates/") for rel in changed):
        i18n = check_i18n(root, all_rs)
        errors.extend(f"[i18n] {x}" for x in i18n["errors"])  # type: ignore[arg-type]
        warnings.extend(f"[i18n] {x}" for x in i18n["warnings"])  # type: ignore[arg-type]
        unused = i18n["unused_keys"]  # type: ignore[assignment]
        if unused and any(rel.startswith("crates/i18n/") for rel in changed):
            warnings.append(
                f"[i18n] {len(unused)} unused key(s) in en.json (first 8: {', '.join(unused[:8])})"
            )

    print(f"code_health check: {len(changed)} changed file(s), {len(errors)} error(s), {len(warnings)} warning(s)")
    for e in errors:
        print("  ERROR:", e)
    for w in warnings:
        print("  WARN: ", w)
    return 1 if errors or (strict and warnings) else 0


def cmd_scan(root: Path, top: int) -> int:
    all_rs = list_rust_files(root)

    # Oversized files
    sized = sorted(((p.stat().st_size, p.relative_to(root).as_posix()) for p in all_rs), reverse=True)
    oversized = [(sz, rel) for sz, rel in sized if sz > OVERSIZED_BYTES]

    # Huge functions
    huge_fns: list[dict[str, object]] = []
    for p in all_rs:
        huge_fns.extend(find_long_functions(root, p))
    huge_fns.sort(key=lambda f: -int(f["lines"]))

    # Clones
    clones = find_clones(root, all_rs)

    # i18n
    i18n = check_i18n(root, all_rs)

    # CRLF across tracked files
    tracked = git_lines(root, "ls-files")
    lf_issues = check_crlf(root, tracked)

    print(f"=== Open Explorer code_health scan ({len(all_rs)} Rust files under crates/) ===")
    print(f"\n[1] Oversized Rust files (> {OVERSIZED_BYTES // 1024} KB): {len(oversized)}")
    for sz, rel in oversized[:top]:
        print(f"  {sz // 1024:4d} KB  {rel}")

    print(f"\n[2] Huge Rust functions (> {HUGE_FN_LINES} lines): {len(huge_fns)} (top {min(top, len(huge_fns))})")
    for fn in huge_fns[:top]:
        print(f"  {int(fn['lines']):4d} lines  {fn['file']}:{fn['start']}-{fn['end']} fn {fn['name']}")

    print(f"\n[3] Normalized clones (>= {MIN_CLONE_LINES} lines): {len(clones)} families (top {min(top, len(clones))})")
    for fam in clones[:top]:
        spans = fam["spans"]  # type: ignore[assignment]
        locs = ", ".join(f"{s['file']}:{s['start']}-{s['end']}" for s in spans[:3])
        if len(spans) > 3:
            locs += f" (+{len(spans) - 3} more)"
        print(f"  {int(fam['norm_lines']):3d} lines x{fam['occurrences']}: {locs}")

    print(
        f"\n[4] i18n ({i18n.get('total_en_keys', 0)} keys, {i18n.get('total_en_bases', 0)} bases): "
        f"{len(i18n['errors'])} error(s), {len(i18n['warnings'])} warning(s), "
        f"{len(i18n['unused_keys'])} unused key candidate(s)"
    )
    for e in i18n["errors"]:  # type: ignore[attr-defined]
        print("  ERROR:", e)
    for w in i18n["warnings"]:  # type: ignore[attr-defined]
        print("  WARN: ", w)
    unused = i18n["unused_keys"]  # type: ignore[assignment]
    if unused:
        print(f"  Unused sample ({min(top, len(unused))}/{len(unused)}): {', '.join(unused[:top])}")

    print(f"\n[5] Bare-LF tracked files (excluding .gitattributes LF rules & Cargo.lock): {len(lf_issues)}")
    for issue in lf_issues[:top]:
        print("  LF:", issue)
    return 0


def main() -> None:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_check = sub.add_parser("check", help="Check changed/untracked files")
    p_check.add_argument("--base", help="Compare against git ref (default: HEAD + untracked)")
    p_check.add_argument("--strict", action="store_true", help="Exit 1 on warnings too")

    p_scan = sub.add_parser("scan", help="Scan whole crates/ tree")
    p_scan.add_argument("--top", type=int, default=15, help="Max items per section (default: 15)")

    args = parser.parse_args()
    root = repo_root()
    if args.cmd == "check":
        sys.exit(cmd_check(root, args.base, args.strict))
    else:
        sys.exit(cmd_scan(root, args.top))


if __name__ == "__main__":
    main()
