#!/usr/bin/env python3
"""Fetch all OPML files from ginobefun/BestBlogs/opml, tag each unique feed by
source filename/category, and merge them into a single deduplicated OPML 2.0 file.

Pure Python 3 standard library (no third-party dependencies).
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Tuple

REPO_OWNER = "ginobefun"
REPO_NAME = "BestBlogs"
OPML_ROOT = "opml"
USER_AGENT = "bestblogs-opml-merger/1.0"

# Dimension key -> (Chinese dimension label, XML attribute name)
DIMENSIONS: Dict[str, Tuple[str, str]] = {
    "bundle": ("合集", "bundle"),
    "priority": ("优先级", "priority"),
    "topic": ("主题", "topic"),
    "platform": ("平台", "platform"),
    "type": ("类型", "contentType"),
    "language": ("语言", "language"),
    "extra": ("其他", "extraTags"),
}

DIMENSION_ORDER: Tuple[str, ...] = (
    "bundle",
    "priority",
    "topic",
    "platform",
    "type",
    "language",
    "extra",
)

# Relative path under `opml/` -> (dimension_key, tag_label)
FILE_TAG_MAP: Dict[str, Tuple[str, str]] = {
    # 入门包和完整包
    "bestblogs_starter.opml": ("bundle", "精选入门包"),
    "bestblogs_public_rss.opml": ("bundle", "完整订阅包"),
    # 按优先级选
    "priorities/high.opml": ("priority", "高优先级"),
    "priorities/medium.opml": ("priority", "中优先级"),
    "priorities/normal.opml": ("priority", "普通优先级"),
    # 按主题选
    "topics/ai.opml": ("topic", "人工智能"),
    "topics/programming.opml": ("topic", "编程技术"),
    "topics/product-design.opml": ("topic", "产品设计"),
    "topics/business-tech.opml": ("topic", "商业科技"),
    "topics/finance.opml": ("topic", "财经经济"),
    "topics/productivity.opml": ("topic", "效率成长"),
    "topics/news.opml": ("topic", "媒体资讯"),
    "topics/culture.opml": ("topic", "生活文化"),
    "topics/sports.opml": ("topic", "体育"),
    # 按平台选
    "platforms/web.opml": ("platform", "网站与独立播客"),
    "platforms/wechat.opml": ("platform", "微信公众号"),
    "platforms/x.opml": ("platform", "X / Twitter"),
    "bestblogs_youtube_opml_all.opml": ("platform", "YouTube"),
    "bestblogs_bilibili_opml_all.opml": ("platform", "B 站"),
    "bestblogs_podcast_opml_all.opml": ("platform", "小宇宙"),
    # 按内容类型选
    "types/articles.opml": ("type", "文章"),
    "types/podcasts.opml": ("type", "播客"),
    "types/videos.opml": ("type", "视频"),
    # 按语言选
    "languages/zh.opml": ("language", "中文"),
    "languages/en.opml": ("language", "英文"),
}

# Fallback folder -> dimension mapping if the upstream repo adds new OPML files
DIR_TO_DIMENSION: Dict[str, str] = {
    "priorities": "priority",
    "topics": "topic",
    "platforms": "platform",
    "types": "type",
    "languages": "language",
}

# Canonical tag ordering per dimension (matches README / user specification)
TAG_ORDER: Dict[str, List[str]] = {
    "bundle": ["精选入门包", "完整订阅包"],
    "priority": ["高优先级", "中优先级", "普通优先级"],
    "topic": [
        "人工智能",
        "编程技术",
        "产品设计",
        "商业科技",
        "财经经济",
        "效率成长",
        "媒体资讯",
        "生活文化",
        "体育",
    ],
    "platform": [
        "网站与独立播客",
        "微信公众号",
        "X / Twitter",
        "YouTube",
        "B 站",
        "小宇宙",
    ],
    "type": ["文章", "播客", "视频"],
    "language": ["中文", "英文"],
}

# File processing order so feed appearance preserves BestBlogs quality ranking
FILE_ORDER: List[str] = list(FILE_TAG_MAP.keys())


@dataclass
class FeedRecord:
    xml_url: str
    text: str
    title: str
    feed_type: str = "rss"
    html_url: Optional[str] = None
    description: Optional[str] = None
    tags_by_dim: Dict[str, List[str]] = field(
        default_factory=lambda: defaultdict(list)
    )
    source_files: List[str] = field(default_factory=list)
    first_seen_order: int = 0

    def add_tag(self, dim: str, tag: str, rel_path: str) -> None:
        if tag not in self.tags_by_dim[dim]:
            self.tags_by_dim[dim].append(tag)
        if rel_path not in self.source_files:
            self.source_files.append(rel_path)


def http_get(
    url: str,
    token: Optional[str] = None,
    timeout: int = 30,
    retries: int = 3,
) -> bytes:
    headers = {"User-Agent": USER_AGENT}
    if token:
        headers["Authorization"] = f"Bearer {token}"

    last_err: Optional[Exception] = None
    for attempt in range(1, retries + 1):
        req = urllib.request.Request(url, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.read()
        except urllib.error.HTTPError as err:
            last_err = err
            # Do not retry client errors other than 429
            if 400 <= err.code < 500 and err.code != 429:
                raise
        except (urllib.error.URLError, TimeoutError, OSError) as err:
            last_err = err
        if attempt < retries:
            time.sleep(1.5 * attempt)

    assert last_err is not None
    raise last_err


def discover_github_opml_files(
    owner: str,
    repo: str,
    ref: str,
    root_path: str,
    token: Optional[str] = None,
) -> List[Tuple[str, str]]:
    """Recursively list all `.opml` files under `root_path` via GitHub Contents API.

    Returns a list of `(rel_path, raw_download_url)` pairs.
    """
    found: List[Tuple[str, str]] = []

    def walk(api_path: str) -> None:
        quoted = urllib.parse.quote(api_path)
        url = (
            f"https://api.github.com/repos/{owner}/{repo}/contents/{quoted}"
            f"?ref={urllib.parse.quote(ref)}"
        )
        data = json.loads(http_get(url, token=token).decode("utf-8"))
        if not isinstance(data, list):
            return
        for item in data:
            item_type = item.get("type")
            item_path = item.get("path", "")
            if item_type == "dir":
                walk(item_path)
            elif item_type == "file" and item_path.lower().endswith(".opml"):
                rel = item_path
                prefix = f"{root_path}/"
                if rel.startswith(prefix):
                    rel = rel[len(prefix) :]
                dl_url = item.get("download_url") or build_raw_url(
                    owner, repo, ref, item_path
                )
                found.append((rel, dl_url))

    try:
        walk(root_path)
        return found
    except urllib.error.HTTPError as err:
        print(
            f"[warn] GitHub API discovery failed (HTTP {err.code}); "
            "falling back to known 25 OPML paths via raw.githubusercontent.com",
            file=sys.stderr,
        )
        return [
            (rel, build_raw_url(owner, repo, ref, f"{root_path}/{rel}"))
            for rel in FILE_ORDER
        ]


def build_raw_url(owner: str, repo: str, ref: str, full_path: str) -> str:
    quoted = urllib.parse.quote(full_path)
    return f"https://raw.githubusercontent.com/{owner}/{repo}/{ref}/{quoted}"


def resolve_tag(rel_path: str) -> Tuple[str, str, bool]:
    """Return `(dimension_key, tag_label, is_known_mapping)` for a relative OPML path."""
    norm = rel_path.replace("\\", "/").lstrip("/")
    if norm in FILE_TAG_MAP:
        dim, tag = FILE_TAG_MAP[norm]
        return dim, tag, True

    parts = norm.split("/")
    stem = Path(norm).stem
    if len(parts) >= 2 and parts[0] in DIR_TO_DIMENSION:
        return DIR_TO_DIMENSION[parts[0]], stem, False
    return "extra", stem, False


def parse_opml_bytes(xml_bytes: bytes) -> List[Dict[str, str]]:
    root = ET.fromstring(xml_bytes)
    body = root.find("body")
    if body is None:
        return []
    feeds: List[Dict[str, str]] = []
    for outline in body.iter("outline"):
        xml_url = (outline.attrib.get("xmlUrl") or "").strip()
        if not xml_url:
            continue
        feeds.append(dict(outline.attrib))
    return feeds


def sort_tags(dim: str, tags: List[str]) -> List[str]:
    order = TAG_ORDER.get(dim, [])
    rank = {name: idx for idx, name in enumerate(order)}
    return sorted(tags, key=lambda t: (rank.get(t, len(order)), t))


def build_merged_opml(
    feeds: List[FeedRecord],
    group_by: str,
    tag_format: str,
    include_source_files: bool,
    source_url: str,
) -> ET.ElementTree:
    opml = ET.Element("opml", {"version": "2.0"})

    head = ET.SubElement(opml, "head")
    ET.SubElement(head, "title").text = (
        f"BestBlogs Merged RSS Subscriptions ({len(feeds)})"
    )
    ET.SubElement(head, "ownerName").text = "BestBlogs"
    ET.SubElement(head, "ownerId").text = source_url

    body = ET.SubElement(opml, "body")

    def make_outline_attrs(rec: FeedRecord) -> Dict[str, str]:
        attrs: Dict[str, str] = {
            "text": rec.text,
            "title": rec.title,
            "type": rec.feed_type or "rss",
            "xmlUrl": rec.xml_url,
        }
        if rec.html_url:
            attrs["htmlUrl"] = rec.html_url
        if rec.description:
            attrs["description"] = rec.description

        category_tokens: List[str] = []
        dim_attrs: Dict[str, str] = {}

        for dim in DIMENSION_ORDER:
            raw_tags = rec.tags_by_dim.get(dim)
            if not raw_tags:
                continue
            ordered = sort_tags(dim, raw_tags)
            dim_label, xml_attr = DIMENSIONS[dim]
            dim_attrs[xml_attr] = ",".join(ordered)
            for tag in ordered:
                if tag_format == "scoped":
                    category_tokens.append(f"{dim_label}/{tag}")
                else:
                    category_tokens.append(tag)

        if category_tokens:
            attrs["category"] = ",".join(category_tokens)
        attrs.update(dim_attrs)

        if include_source_files and rec.source_files:
            attrs["sourceFiles"] = ",".join(sorted(rec.source_files))
        return attrs

    if group_by == "none":
        for rec in feeds:
            ET.SubElement(body, "outline", make_outline_attrs(rec))
    else:
        grouped: Dict[str, List[FeedRecord]] = defaultdict(list)
        for rec in feeds:
            dim_tags = sort_tags(group_by, rec.tags_by_dim.get(group_by, []))
            group_name = dim_tags[0] if dim_tags else "未分类"
            grouped[group_name].append(rec)

        ordered_groups = sort_tags(
            group_by, [g for g in grouped.keys() if g != "未分类"]
        )
        if "未分类" in grouped:
            ordered_groups.append("未分类")

        for group_name in ordered_groups:
            group_el = ET.SubElement(
                body, "outline", {"text": group_name, "title": group_name}
            )
            for rec in grouped[group_name]:
                ET.SubElement(group_el, "outline", make_outline_attrs(rec))

    tree = ET.ElementTree(opml)
    if hasattr(ET, "indent"):
        ET.indent(tree, space="  ", level=0)
    return tree


def load_local_opml_files(local_dir: Path) -> Dict[str, bytes]:
    data: Dict[str, bytes] = {}
    for path in sorted(local_dir.rglob("*.opml")):
        rel = path.relative_to(local_dir).as_posix()
        data[rel] = path.read_bytes()
    return data


def fetch_remote_opml_files(
    file_entries: List[Tuple[str, str]],
    workers: int,
    token: Optional[str],
    save_raw_dir: Optional[Path],
) -> Dict[str, bytes]:
    results: Dict[str, bytes] = {}

    def worker(entry: Tuple[str, str]) -> Tuple[str, bytes]:
        rel, url = entry
        content = http_get(url, token=token)
        if save_raw_dir is not None:
            dest = save_raw_dir / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(content)
        return rel, content

    with ThreadPoolExecutor(max_workers=max(1, workers)) as executor:
        futures = [executor.submit(worker, entry) for entry in file_entries]
        for fut in as_completed(futures):
            rel, content = fut.result()
            results[rel] = content
    return results


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Fetch all OPML files from ginobefun/BestBlogs/opml, tag each unique feed "
            "by source filename, and emit a single deduplicated OPML 2.0 file."
        )
    )
    parser.add_argument(
        "-o",
        "--output",
        type=Path,
        default=Path("bestblogs_merged.opml"),
        help="Output path for the merged OPML file (default: bestblogs_merged.opml)",
    )
    parser.add_argument(
        "--group-by",
        choices=["topic", "priority", "platform", "type", "language", "none"],
        default="topic",
        help="Top-level <outline> folder grouping in output OPML (default: topic)",
    )
    parser.add_argument(
        "--tag-format",
        choices=["flat", "scoped"],
        default="flat",
        help=(
            "Format of OPML `category` attribute: "
            "'flat' (e.g. 高优先级,人工智能) or 'scoped' (e.g. 优先级/高优先级,主题/人工智能)"
        ),
    )
    parser.add_argument(
        "--exclude-full-tag",
        action="store_true",
        help="Omit the ubiquitous '完整订阅包' tag (from bestblogs_public_rss.opml)",
    )
    parser.add_argument(
        "--include-source-files",
        action="store_true",
        help="Include a `sourceFiles` attribute listing every source .opml file",
    )
    parser.add_argument(
        "--ref",
        default="main",
        help="Git branch/tag in ginobefun/BestBlogs (default: main)",
    )
    parser.add_argument(
        "--workers",
        type=int,
        default=8,
        help="Concurrent download threads (default: 8)",
    )
    parser.add_argument(
        "--token",
        default=os.environ.get("GITHUB_TOKEN"),
        help="Optional GitHub token (or set GITHUB_TOKEN env var) to raise API rate limit",
    )
    parser.add_argument(
        "--save-raw-dir",
        type=Path,
        default=None,
        help="Optional directory to save downloaded raw .opml files",
    )
    parser.add_argument(
        "--local-dir",
        type=Path,
        default=None,
        help="Read .opml files from a local directory instead of fetching from GitHub",
    )
    return parser.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    args = parse_args(argv)

    if args.local_dir is not None:
        if not args.local_dir.is_dir():
            print(f"[error] Local directory not found: {args.local_dir}", file=sys.stderr)
            return 1
        raw_files = load_local_opml_files(args.local_dir)
        print(f"Loaded {len(raw_files)} local OPML files from {args.local_dir}")
    else:
        entries = discover_github_opml_files(
            REPO_OWNER, REPO_NAME, args.ref, OPML_ROOT, token=args.token
        )
        print(f"Discovered {len(entries)} OPML files in {REPO_OWNER}/{REPO_NAME}/{OPML_ROOT}")
        raw_files = fetch_remote_opml_files(
            entries,
            workers=args.workers,
            token=args.token,
            save_raw_dir=args.save_raw_dir,
        )
        print(f"Downloaded {len(raw_files)} OPML files")

    # Sort files deterministically so quality-ranked files establish initial order
    file_rank = {name: idx for idx, name in enumerate(FILE_ORDER)}
    ordered_rel_paths = sorted(
        raw_files.keys(), key=lambda p: (file_rank.get(p, len(FILE_ORDER)), p)
    )

    records_by_url: Dict[str, FeedRecord] = {}
    unmapped_files: List[Tuple[str, str, str]] = []
    per_file_counts: Dict[str, int] = {}
    seq = 0

    for rel_path in ordered_rel_paths:
        dim, tag, is_known = resolve_tag(rel_path)
        if not is_known:
            unmapped_files.append((rel_path, dim, tag))

        skip_tag = args.exclude_full_tag and rel_path == "bestblogs_public_rss.opml"
        outlines = parse_opml_bytes(raw_files[rel_path])
        per_file_counts[rel_path] = len(outlines)

        for attrs in outlines:
            xml_url = attrs["xmlUrl"].strip()
            rec = records_by_url.get(xml_url)
            if rec is None:
                title = (attrs.get("title") or attrs.get("text") or xml_url).strip()
                text = (attrs.get("text") or title).strip()
                rec = FeedRecord(
                    xml_url=xml_url,
                    text=text,
                    title=title,
                    feed_type=(attrs.get("type") or "rss").strip(),
                    html_url=(attrs.get("htmlUrl") or "").strip() or None,
                    description=(attrs.get("description") or "").strip() or None,
                    first_seen_order=seq,
                )
                records_by_url[xml_url] = rec
                seq += 1
            else:
                if not rec.html_url and attrs.get("htmlUrl"):
                    rec.html_url = attrs["htmlUrl"].strip()
                if not rec.description and attrs.get("description"):
                    rec.description = attrs["description"].strip()

            if not skip_tag:
                rec.add_tag(dim, tag, rel_path)
            elif rel_path not in rec.source_files:
                rec.source_files.append(rel_path)

    # Sort feeds: starter first, then priority (high -> medium -> normal), then appearance order
    priority_rank = {"高优先级": 0, "中优先级": 1, "普通优先级": 2}

    def feed_sort_key(rec: FeedRecord) -> Tuple[int, int, int]:
        is_starter = 0 if "精选入门包" in rec.tags_by_dim.get("bundle", []) else 1
        p_tags = rec.tags_by_dim.get("priority", [])
        p_rank = min((priority_rank.get(t, 9) for t in p_tags), default=9)
        return (is_starter, p_rank, rec.first_seen_order)

    merged_feeds = sorted(records_by_url.values(), key=feed_sort_key)

    source_url = f"https://github.com/{REPO_OWNER}/{REPO_NAME}/tree/{args.ref}/{OPML_ROOT}"
    tree = build_merged_opml(
        merged_feeds,
        group_by=args.group_by,
        tag_format=args.tag_format,
        include_source_files=args.include_source_files,
        source_url=source_url,
    )

    args.output.parent.mkdir(parents=True, exist_ok=True)
    tree.write(args.output, encoding="utf-8", xml_declaration=True)

    # Print summary
    print(f"\nMerged {len(merged_feeds)} unique feeds -> {args.output.resolve()}")
    if unmapped_files:
        print("\nUnmapped files (auto-inferred):")
        for rel, dim, tag in unmapped_files:
            print(f"  - {rel} -> {DIMENSIONS[dim][0]}/{tag}")

    print("\nTag distribution:")
    for dim in DIMENSION_ORDER:
        counts: Counter[str] = Counter()
        for rec in merged_feeds:
            for tag in rec.tags_by_dim.get(dim, []):
                counts[tag] += 1
        if not counts:
            continue
        dim_label = DIMENSIONS[dim][0]
        ordered_tags = sort_tags(dim, list(counts.keys()))
        parts = [f"{t}: {counts[t]}" for t in ordered_tags]
        print(f"  {dim_label}: " + " | ".join(parts))

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
