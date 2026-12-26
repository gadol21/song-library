#!/usr/bin/env python3
"""Extract slides, text, click-reveal animation hints, notes, audio, and images from a legacy .pptx file.

Uses only the Python standard library (zero external dependencies).
Outputs a clean manifest.json plus extracted audio and image files into the output directory so an
agent can inspect them and drive the local Sing-Along Studio MCP server.

Usage:
    python extract_pptx.py <input.pptx> <output_dir>
"""

from __future__ import annotations

import json
import posixpath
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

NS = {
    "p": "http://schemas.openxmlformats.org/presentationml/2006/main",
    "a": "http://schemas.openxmlformats.org/drawingml/2006/main",
    "r": "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "rel": "http://schemas.openxmlformats.org/package/2006/relationships",
    "p14": "http://schemas.microsoft.com/office/powerpoint/2010/main",
}

AUDIO_EXTS = {".mp3", ".m4a", ".wav", ".ogg", ".flac", ".aac", ".wma", ".aiff", ".opus"}
VIDEO_EXTS = {".mp4", ".m4v", ".mov", ".wmv", ".avi", ".mkv", ".webm"}
MP4_FAMILY_EXTS = {".mp4", ".m4v", ".m4a", ".mov"}
IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".svg", ".emf", ".wmf"}
SYMPHONIA_SUPPORTED_AUDIO = {".mp3", ".m4a", ".wav", ".ogg", ".flac", ".aac", ".mp4", ".aiff"}
SUPPORTED_HIDA_IMAGES = {".png", ".jpg", ".jpeg"}


def inspect_mp4_tracks(data: bytes) -> tuple[bool, bool]:
    """Walk MP4/MOV container boxes to detect whether video ('vide') and audio ('soun') tracks exist."""
    container_boxes = {b"moov", b"trak", b"mdia", b"edts", b"udta"}
    has_video = False
    has_audio = False

    def walk(start: int, end: int) -> None:
        nonlocal has_video, has_audio
        pos = start
        while pos + 8 <= end:
            size, box_type = struct.unpack_from(">I4s", data, pos)
            header_len = 8
            if size == 1:
                if pos + 16 > end:
                    break
                size = struct.unpack_from(">Q", data, pos + 8)[0]
                header_len = 16
            elif size == 0:
                size = end - pos
            if size < header_len or pos + size > end:
                break
            body_start = pos + header_len
            box_end = pos + size
            if box_type == b"hdlr" and body_start + 12 <= box_end:
                # FullBox: 4 bytes version/flags + 4 bytes pre_defined + 4 bytes handler_type
                handler = data[body_start + 8 : body_start + 12]
                if handler == b"vide":
                    has_video = True
                elif handler == b"soun":
                    has_audio = True
            elif box_type in container_boxes:
                walk(body_start, box_end)
            pos = box_end

    walk(0, len(data))
    return has_video, has_audio


def parse_rels(zf: zipfile.ZipFile, rels_path: str) -> dict[str, dict]:
    if rels_path not in zf.namelist():
        return {}
    root = ET.fromstring(zf.read(rels_path))
    rels: dict[str, dict] = {}
    for rel in root.findall("rel:Relationship", NS):
        rid = rel.attrib.get("Id", "")
        rels[rid] = {
            "id": rid,
            "type": rel.attrib.get("Type", ""),
            "target": rel.attrib.get("Target", ""),
            "target_mode": rel.attrib.get("TargetMode", "Internal"),
        }
    return rels


def resolve_part(base_part: str, target: str) -> str:
    base_dir = posixpath.dirname(base_part)
    joined = posixpath.normpath(posixpath.join(base_dir, target))
    return joined.lstrip("/")


def slide_order(zf: zipfile.ZipFile) -> list[str]:
    pres_path = "ppt/presentation.xml"
    pres_rels = parse_rels(zf, "ppt/_rels/presentation.xml.rels")
    root = ET.fromstring(zf.read(pres_path))
    slides: list[str] = []
    sld_id_lst = root.find("p:sldIdLst", NS)
    if sld_id_lst is not None:
        for sld_id in sld_id_lst.findall("p:sldId", NS):
            rid = sld_id.attrib.get(f"{{{NS['r']}}}id", "")
            rel = pres_rels.get(rid)
            if rel and rel["target_mode"] != "External":
                slides.append(resolve_part(pres_path, rel["target"]))
    return slides


def extract_animated_shape_ids(slide_root: ET.Element) -> list[str]:
    """Return shape IDs referenced by click/sequence timing animations (useful for single-slide Q&A hidot)."""
    ids: list[str] = []
    seen: set[str] = set()
    timing = slide_root.find("p:timing", NS)
    if timing is None:
        return ids
    for sp_tgt in timing.findall(".//p:spTgt", NS):
        spid = sp_tgt.attrib.get("spid")
        if spid and spid not in seen:
            seen.add(spid)
            ids.append(spid)
    return ids


def extract_shapes(slide_root: ET.Element, animated_ids: set[str]) -> list[dict]:
    shapes: list[dict] = []
    for sp in slide_root.findall(".//p:sp", NS):
        nv = sp.find("p:nvSpPr/p:cNvPr", NS)
        sp_id = nv.attrib.get("id", "") if nv is not None else ""
        sp_name = nv.attrib.get("name", "") if nv is not None else ""
        paragraphs: list[str] = []
        for p in sp.findall(".//a:p", NS):
            runs = [t.text for t in p.findall(".//a:t", NS) if t.text]
            line = "".join(runs).strip()
            if line:
                paragraphs.append(line)
        text = "\n".join(paragraphs).strip()
        if text:
            shapes.append(
                {
                    "shape_id": sp_id,
                    "name": sp_name,
                    "animated": sp_id in animated_ids,
                    "text": text,
                }
            )
    return shapes


def extract_notes(zf: zipfile.ZipFile, slide_path: str, slide_rels: dict[str, dict]) -> str:
    for rel in slide_rels.values():
        if rel["target_mode"] == "External":
            continue
        if rel["type"].endswith("/notesSlide"):
            notes_path = resolve_part(slide_path, rel["target"])
            if notes_path in zf.namelist():
                root = ET.fromstring(zf.read(notes_path))
                lines = []
                for p in root.findall(".//a:p", NS):
                    runs = [t.text for t in p.findall(".//a:t", NS) if t.text]
                    line = "".join(runs).strip()
                    if line:
                        lines.append(line)
                return "\n".join(lines).strip()
    return ""


def extract_pptx(pptx_path: Path, out_dir: Path) -> dict:
    media_dir = out_dir / "media"
    images_dir = out_dir / "images"
    media_dir.mkdir(parents=True, exist_ok=True)
    images_dir.mkdir(parents=True, exist_ok=True)

    extracted_cache: dict[str, str] = {}
    warnings: list[str] = []
    slides_out: list[dict] = []

    with zipfile.ZipFile(pptx_path, "r") as zf:
        all_names = set(zf.namelist())
        ordered_slides = slide_order(zf)

        for idx, slide_path in enumerate(ordered_slides, start=1):
            if slide_path not in all_names:
                continue
            slide_root = ET.fromstring(zf.read(slide_path))
            rels_path = posixpath.join(
                posixpath.dirname(slide_path),
                "_rels",
                posixpath.basename(slide_path) + ".rels",
            )
            rels = parse_rels(zf, rels_path)

            animated_ids = extract_animated_shape_ids(slide_root)
            shapes = extract_shapes(slide_root, set(animated_ids))
            notes = extract_notes(zf, slide_path, rels)

            audio_items: list[dict] = []
            video_items: list[dict] = []
            image_items: list[dict] = []
            external_links: list[dict] = []
            seen_parts_on_slide: set[str] = set()

            for rel in rels.values():
                rel_type_short = rel["type"].rsplit("/", 1)[-1]
                target = rel["target"].strip()
                ext = Path(target.split("?")[0]).suffix.lower()

                if rel["target_mode"] == "External":
                    # PowerPoint emits placeholder Target="NULL" on embedded p14:media relationships
                    if not target or target.upper() == "NULL":
                        continue
                    if rel_type_short in {"audio", "video", "media"} or ext in (AUDIO_EXTS | VIDEO_EXTS):
                        warn = f"Slide {idx}: external {rel_type_short} link (not embedded): {target}"
                        warnings.append(warn)
                        external_links.append({"kind": rel_type_short, "target": target})
                    continue

                if not target.startswith("../media/") and "/media/" not in target:
                    continue

                part_path = resolve_part(slide_path, target)
                if part_path not in all_names or part_path in seen_parts_on_slide:
                    continue
                seen_parts_on_slide.add(part_path)

                raw_bytes = zf.read(part_path)
                orig_name = posixpath.basename(part_path)

                is_audio_rel = rel_type_short in {"audio", "media"} and ext in AUDIO_EXTS
                is_video_rel = rel_type_short in {"video", "media"} and ext in VIDEO_EXTS

                # PowerPoint frequently embeds audio-only tracks in .mp4 containers (no video track).
                # Reclassify those as audio (.m4a) so downstream tools never treat them as frame-based videos.
                if is_video_rel and ext in MP4_FAMILY_EXTS:
                    has_video, has_audio = inspect_mp4_tracks(raw_bytes)
                    if not has_video and has_audio:
                        if part_path not in extracted_cache:
                            stem = Path(orig_name).stem
                            dest = media_dir / f"slide{idx:03d}_{stem}.m4a"
                            dest.write_bytes(raw_bytes)
                            extracted_cache[part_path] = str(dest.resolve())
                        audio_items.append(
                            {
                                "part": part_path,
                                "path": extracted_cache[part_path],
                                "ext": ".m4a",
                                "original_ext": ext,
                                "bytes": len(raw_bytes),
                                "supported_natively": True,
                            }
                        )
                        continue
                    if part_path not in extracted_cache:
                        dest = media_dir / f"slide{idx:03d}_{orig_name}"
                        dest.write_bytes(raw_bytes)
                        extracted_cache[part_path] = str(dest.resolve())
                    supported = ext in SYMPHONIA_SUPPORTED_AUDIO
                    if not supported:
                        warnings.append(
                            f"Slide {idx}: video '{orig_name}' ({ext}) is not natively decodable as audio; extract/convert audio to .mp3 first."
                        )
                    video_items.append(
                        {
                            "part": part_path,
                            "path": extracted_cache[part_path],
                            "ext": ext,
                            "bytes": len(raw_bytes),
                            "has_video_track": has_video,
                            "has_audio_track": has_audio,
                            "audio_supported_natively": supported,
                        }
                    )
                    continue

                if is_audio_rel:
                    if part_path not in extracted_cache:
                        dest = media_dir / f"slide{idx:03d}_{orig_name}"
                        dest.write_bytes(raw_bytes)
                        extracted_cache[part_path] = str(dest.resolve())
                    supported = ext in SYMPHONIA_SUPPORTED_AUDIO
                    if not supported:
                        warnings.append(
                            f"Slide {idx}: audio '{orig_name}' ({ext}) is not natively supported by Sing-Along Studio; convert to .mp3 first."
                        )
                    audio_items.append(
                        {
                            "part": part_path,
                            "path": extracted_cache[part_path],
                            "ext": ext,
                            "bytes": len(raw_bytes),
                            "supported_natively": supported,
                        }
                    )
                elif is_video_rel:
                    if part_path not in extracted_cache:
                        dest = media_dir / f"slide{idx:03d}_{orig_name}"
                        dest.write_bytes(raw_bytes)
                        extracted_cache[part_path] = str(dest.resolve())
                    supported = ext in SYMPHONIA_SUPPORTED_AUDIO
                    if not supported:
                        warnings.append(
                            f"Slide {idx}: video '{orig_name}' ({ext}) is not natively decodable as audio; extract/convert audio to .mp3 first."
                        )
                    video_items.append(
                        {
                            "part": part_path,
                            "path": extracted_cache[part_path],
                            "ext": ext,
                            "bytes": len(raw_bytes),
                            "has_video_track": True,
                            "has_audio_track": True,
                            "audio_supported_natively": supported,
                        }
                    )
                elif rel_type_short == "image" or ext in IMAGE_EXTS:
                    if part_path not in extracted_cache:
                        dest = images_dir / f"slide{idx:03d}_{orig_name}"
                        dest.write_bytes(raw_bytes)
                        extracted_cache[part_path] = str(dest.resolve())
                    image_items.append(
                        {
                            "part": part_path,
                            "path": extracted_cache[part_path],
                            "ext": ext,
                            "bytes": len(raw_bytes),
                            "hida_image_supported": ext in SUPPORTED_HIDA_IMAGES,
                        }
                    )

            slides_out.append(
                {
                    "slide_number": idx,
                    "part": slide_path,
                    "full_text": "\n\n".join(s["text"] for s in shapes),
                    "shapes": shapes,
                    "animated_shape_ids": animated_ids,
                    "notes": notes,
                    "audio": audio_items,
                    "video": video_items,
                    "images": image_items,
                    "external_media_links": external_links,
                }
            )

    manifest = {
        "source_pptx": str(pptx_path.resolve()),
        "output_dir": str(out_dir.resolve()),
        "slide_count": len(slides_out),
        "warnings": warnings,
        "slides": slides_out,
    }
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    return manifest


def main() -> int:
    if len(sys.argv) != 3:
        print("Usage: python extract_pptx.py <input.pptx> <output_dir>", file=sys.stderr)
        return 2
    pptx_path = Path(sys.argv[1])
    out_dir = Path(sys.argv[2])
    if not pptx_path.is_file():
        print(f"File not found: {pptx_path}", file=sys.stderr)
        return 1
    out_dir.mkdir(parents=True, exist_ok=True)
    manifest = extract_pptx(pptx_path, out_dir)
    audio_count = sum(len(s["audio"]) for s in manifest["slides"])
    video_count = sum(len(s["video"]) for s in manifest["slides"])
    image_count = sum(len(s["images"]) for s in manifest["slides"])
    print(
        f"Extracted {manifest['slide_count']} slides "
        f"({audio_count} audio, {video_count} video, {image_count} image refs, "
        f"{len(manifest['warnings'])} warnings) -> {out_dir / 'manifest.json'}"
    )
    for w in manifest["warnings"]:
        print(f"WARNING: {w}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
