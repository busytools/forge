"""Add a slide to a PPTX: duplicate an existing slide or instantiate a layout.

Does all of the package bookkeeping, so the deck stays valid:
  - writes the new ppt/slides/slideN.xml (and its .rels, minus any
    notesSlide reference, so the source's speaker notes aren't shared)
  - registers it in [Content_Types].xml
  - adds a slide relationship with a fresh rId to presentation.xml.rels
  - inserts <p:sldId id="..." r:id="..."/> with a fresh id into
    <p:sldIdLst> - at the end, or after --after SLIDE
  - counts the new slide in docProps/app.xml

Works on an unpacked directory (during an editing session) or directly on a
.pptx/.potx file (extracted to a temp dir, then rezipped atomically; the
temp dir is discarded, so unpack the output if you still need to edit the
new slide's content).

Usage:
    python add_slide.py unpacked/ slide2.xml                 # duplicate slide2
    python add_slide.py unpacked/ slideLayout3.xml           # new slide from a layout
    python add_slide.py unpacked/ slide2.xml --after slide2.xml
    python add_slide.py deck.pptx slide2.xml                 # rewrite deck.pptx in place
    python add_slide.py deck.pptx slide2.xml -o out.pptx

A duplicated slide still holds the source's content: edit ppt/slides/slideN.xml
(printed on success) to change it. To list layouts: ls <dir>/ppt/slideLayouts/
"""

import argparse
import io
import posixpath
import re
import shutil
import sys
from typing import NoReturn
import tempfile
import zipfile
from pathlib import Path
from xml.parsers.expat import ExpatError
from xml.sax.saxutils import escape as xml_escape, quoteattr

import defusedxml.ElementTree as ET
import defusedxml.minidom
from defusedxml.common import DefusedXmlException

from office.helpers import (
    opc_target,
    refuse_package_symlinks,
    rezip,
    safe_extract,
    slide_list_rids,
)

MINIMAL_SLIDE_XML = '''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr>
        <p:cNvPr id="1" name=""/>
        <p:cNvGrpSpPr/>
        <p:nvPr/>
      </p:nvGrpSpPr>
      <p:grpSpPr>
        <a:xfrm>
          <a:off x="0" y="0"/>
          <a:ext cx="0" cy="0"/>
          <a:chOff x="0" y="0"/>
          <a:chExt cx="0" cy="0"/>
        </a:xfrm>
      </p:grpSpPr>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr>
    <a:masterClrMapping/>
  </p:clrMapOvr>
</p:sld>'''

SHARED_PART_TYPES = ("chart", "diagramData", "oleObject", "package")

NOTES_SLIDE_TYPE_RE = re.compile(r"""Type=["'][^"']*/relationships/notesSlide["']""")
TAGS_TYPE_RE = re.compile(r"""Type=["'][^"']*/relationships/tags["']""")
TAGS_CONTENT_TYPE = "application/vnd.openxmlformats-officedocument.presentationml.tags+xml"
CONTENT_TYPES_CLOSING_TAG = "</Types>"
RELATIONSHIPS_CLOSING_TAG = "</Relationships>"
RELATIONSHIP_RE = re.compile(r"<Relationship\b[^>]*?(?:/>|>.*?</Relationship\s*>)", re.DOTALL)
SLIDE_PART_RE = re.compile(r"slide[0-9]+\.xml")
SLIDE_LAYOUT_PART_RE = re.compile(r"slideLayout[0-9]+\.xml")

SLIDE_ID_MIN = 256
SLIDE_ID_MAX = 2147483647

PRESENTATION_NS = "http://schemas.openxmlformats.org/presentationml/2006/main"
RELATIONSHIP_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
RELATIONSHIP_ID_ATTR = f"{{{RELATIONSHIP_NS}}}id"


def _die(msg: str) -> NoReturn:
    print(f"Error: {msg}", file=sys.stderr)
    sys.exit(1)


def get_next_slide_number(slides_dir: Path) -> int:
    existing = [int(m.group(1)) for f in slides_dir.glob("slide*.xml")
                if (m := re.match(r"slide(\d+)\.xml", f.name))]
    return max(existing) + 1 if existing else 1


def parse_source(source: str) -> tuple[str, str | None]:
    if SLIDE_LAYOUT_PART_RE.fullmatch(source):
        return ("layout", source)
    if SLIDE_PART_RE.fullmatch(source):
        return ("slide", None)
    _die(
        f"{source!r} is not a slide part name; expected slideN.xml or slideLayoutN.xml "
        "- refusing to add a slide"
    )


def _package_part_path(unpacked_dir: Path, relative: tuple[str, ...]) -> Path:
    root = unpacked_dir.resolve()
    candidate = unpacked_dir.joinpath(*relative).resolve()
    if not candidate.is_relative_to(root):
        _die(f"{'/'.join(relative)} resolves outside the package")
    return candidate


def create_slide_from_layout(unpacked_dir: Path, layout_file: str, after: str | None = None) -> str:
    slides_dir = unpacked_dir / "ppt" / "slides"
    rels_dir = slides_dir / "_rels"
    layout_path = _package_part_path(unpacked_dir, ("ppt", "slideLayouts", layout_file))

    if not layout_path.exists():
        _die(f"{layout_path} not found")

    next_num = get_next_slide_number(slides_dir)
    dest = f"slide{next_num}.xml"
    after_rid = _precheck_registration(unpacked_dir, after, dest)
    slides_dir.mkdir(parents=True, exist_ok=True)

    (slides_dir / dest).write_text(MINIMAL_SLIDE_XML, encoding="utf-8")

    rels_dir.mkdir(exist_ok=True)
    target = xml_escape(f"../slideLayouts/{layout_file}", {'"': "&quot;"})
    rels_xml = f'''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="{target}"/>
</Relationships>'''
    (rels_dir / f"{dest}.rels").write_text(rels_xml, encoding="utf-8")

    _register_slide(unpacked_dir, dest, layout_file, after_rid)
    return dest


def duplicate_slide(unpacked_dir: Path, source: str, after: str | None = None) -> str:
    slides_dir = unpacked_dir / "ppt" / "slides"
    rels_dir = slides_dir / "_rels"
    source_slide = _package_part_path(unpacked_dir, ("ppt", "slides", source))

    if not source_slide.exists():
        _die(f"{source_slide} not found")

    next_num = get_next_slide_number(slides_dir)
    dest = f"slide{next_num}.xml"
    after_rid = _precheck_registration(unpacked_dir, after, dest)

    source_rels = rels_dir / f"{source}.rels"
    shared_parts: list[str] = []
    rels_content = ""
    if source_rels.exists():
        rels_content = source_rels.read_text(encoding="utf-8")
        rels_content = RELATIONSHIP_RE.sub(
            lambda m: "" if NOTES_SLIDE_TYPE_RE.search(m.group(0)) else m.group(0),
            rels_content,
        )
        _validate_tags_relationships(unpacked_dir, rels_content, f"ppt/slides/{dest}")
        rels_content = RELATIONSHIP_RE.sub(
            lambda m: _with_own_tags_part(unpacked_dir, m.group(0), f"ppt/slides/{dest}")
            if TAGS_TYPE_RE.search(m.group(0)) else m.group(0),
            rels_content,
        )
        shared_parts = sorted({
            t for t in re.findall(r'Type="[^"]*/relationships/(\w+)"', rels_content)
            if t in SHARED_PART_TYPES
        })

    shutil.copy2(source_slide, slides_dir / dest)
    if source_rels.exists():
        dest_rels = rels_dir / f"{dest}.rels"
        shutil.copy2(source_rels, dest_rels)
        dest_rels.write_text(rels_content, encoding="utf-8")

    _register_slide(unpacked_dir, dest, source, after_rid)
    if shared_parts:
        print(
            f"Note: {dest} shares its {', '.join(shared_parts)} part(s) with {source} "
            f"(they are referenced, not copied) - editing those parts changes both slides"
        )
    return dest


def _read_content_types(unpacked_dir: Path) -> tuple[Path, str]:
    path = unpacked_dir / "[Content_Types].xml"
    if not path.is_file():
        _die(f"{path} not found - is this an unpacked PPTX?")
    text = path.read_text(encoding="utf-8")
    try:
        root = ET.fromstring(text)
    except (ET.ParseError, DefusedXmlException, ValueError) as e:
        _die(f"[Content_Types].xml is unreadable ({e}); refusing to add a slide")
    tag = root.tag if isinstance(root.tag, str) else ""
    root_name = tag.rsplit("}", 1)[-1]
    if root_name != "Types":
        _die(
            f"[Content_Types].xml has unexpected root element <{root_name}> "
            "(expected <Types>); refusing to add a slide"
        )
    if CONTENT_TYPES_CLOSING_TAG not in text:
        _die(
            "[Content_Types].xml has no literal </Types> closing tag "
            "(a prefixed or self-closing root cannot take the new override); "
            "refusing to add a slide"
        )
    return path, text


def _read_presentation_rels(unpacked_dir: Path) -> tuple[Path, str]:
    path = unpacked_dir / "ppt" / "_rels" / "presentation.xml.rels"
    if not path.is_file():
        _die("ppt/_rels/presentation.xml.rels not found - is this an unpacked PPTX?")
    text = path.read_text(encoding="utf-8")
    try:
        root = ET.fromstring(text)
    except (ET.ParseError, DefusedXmlException, ValueError) as e:
        _die(
            f"ppt/_rels/presentation.xml.rels is unreadable ({e}); "
            "refusing to add a slide"
        )
    tag = root.tag if isinstance(root.tag, str) else ""
    root_name = tag.rsplit("}", 1)[-1]
    if root_name != "Relationships":
        _die(
            f"ppt/_rels/presentation.xml.rels has unexpected root element <{root_name}> "
            "(expected <Relationships>); refusing to add a slide"
        )
    if RELATIONSHIPS_CLOSING_TAG not in text:
        _die(
            "ppt/_rels/presentation.xml.rels has no literal </Relationships> closing tag "
            "(a prefixed or self-closing root cannot take the new relationship); "
            "refusing to add a slide"
        )
    return path, text


def _validate_tags_relationships(unpacked_dir: Path, rels_content: str, slide_part: str) -> None:
    for match in RELATIONSHIP_RE.finditer(rels_content):
        relationship = match.group(0)
        if not TAGS_TYPE_RE.search(relationship):
            continue
        target = re.search(r"""Target=["']([^"']*)["']""", relationship)
        try:
            source = opc_target(target.group(1), slide_part) if target else None
        except ValueError:
            source = None
        if source is None:
            continue
        source_rel = (unpacked_dir / source).relative_to(unpacked_dir).as_posix()
        if not source_rel.startswith("ppt/tags/"):
            _die(f"tags part {source_rel!r} is not under ppt/tags/ - refusing to add a slide")
        if any(ch in source_rel for ch in "<>&\"'"):
            _die(f"tags part {source_rel!r} contains XML metacharacters - refusing to add a slide")
        if not (unpacked_dir / source).is_file():
            continue


def _with_own_tags_part(unpacked_dir: Path, relationship: str, slide_part: str) -> str:
    content_types_path, content_types = _read_content_types(unpacked_dir)
    target = re.search(r"""Target=["']([^"']*)["']""", relationship)
    try:
        source = opc_target(target.group(1), slide_part) if target else None
    except ValueError:
        source = None
    if source is None:
        return relationship
    source_rel = (unpacked_dir / source).relative_to(unpacked_dir).as_posix()
    if not source_rel.startswith("ppt/tags/"):
        _die(f"tags part {source_rel!r} is not under ppt/tags/ - refusing to add a slide")
    if any(ch in source_rel for ch in "<>&\"'"):
        _die(f"tags part {source_rel!r} contains XML metacharacters - refusing to add a slide")
    if not (unpacked_dir / source).is_file():
        return relationship

    tags_dir = (unpacked_dir / source).parent
    names = [f.name for f in tags_dir.iterdir()] + re.findall(r"""PartName=["'][^"']*/([^/"']+)["']""", content_types)
    taken = [int(m.group(1)) for name in names if (m := re.fullmatch(r"tag(\d{1,9})\.xml", name, re.I))]
    copy = tags_dir / f"tag{max(taken, default=0) + 1}.xml"
    shutil.copy2(unpacked_dir / source, copy)

    part = copy.relative_to(unpacked_dir).as_posix()
    override = f'<Override PartName={quoteattr("/" + part)} ContentType="{TAGS_CONTENT_TYPE}"/>'
    content_types_path.write_text(
        content_types.replace(CONTENT_TYPES_CLOSING_TAG, f"  {override}\n{CONTENT_TYPES_CLOSING_TAG}"),
        encoding="utf-8",
    )
    relative = posixpath.relpath(part, posixpath.dirname(slide_part))
    return relationship.replace(target.group(0), f"Target={quoteattr(relative)}")


def _qualify(prefix: str, local: str) -> str:
    return f"{prefix}:{local}" if prefix else local


def _parse_presentation(xml: str):
    try:
        return ET.fromstring(xml)
    except (ET.ParseError, DefusedXmlException, ValueError) as e:
        _die(
            f"presentation.xml is unreadable ({e}); refusing to add a slide - "
            "this is a parse failure, not an empty deck"
        )


def _mask_xml_comments(xml: str) -> str:
    return re.sub(r"<!--.*?-->", lambda match: " " * len(match.group(0)), xml, flags=re.DOTALL)


def _prefix_in_scope(xml: str, prefix: str, uri: str, local: str) -> bool:
    pending: dict[str, str] = {}
    stack: list[dict[str, str]] = []
    scope: dict[str, str] = {}
    for event, item in ET.iterparse(io.StringIO(xml), events=("start-ns", "start", "end")):
        if event == "start-ns":
            pending[item[0]] = item[1]
        elif event == "start":
            if pending:
                scope = {**scope, **pending}
                pending = {}
            stack.append(scope)
            if item.tag == f"{{{PRESENTATION_NS}}}{local}":
                return scope.get(prefix) == uri
        else:
            stack.pop()
            if stack:
                scope = stack[-1]
    return False


def _presentation_prefixes(xml: str) -> tuple[str, str]:
    presentation_candidates: list[str] = []
    relationship_candidates: list[str] = []
    for _event, (prefix, uri) in ET.iterparse(io.StringIO(xml), events=("start-ns",)):
        if uri == PRESENTATION_NS and prefix not in presentation_candidates:
            presentation_candidates.append(prefix)
        elif uri == RELATIONSHIP_NS and prefix and prefix not in relationship_candidates:
            relationship_candidates.append(prefix)

    searchable = _mask_xml_comments(xml)
    presentation_prefix = None
    for local in ("sldIdLst", "sldMasterIdLst", "presentation"):
        opening = []
        for prefix in presentation_candidates:
            tag = _qualify(prefix, local)
            if re.search(rf"<{re.escape(tag)}(?=[\s/>])", searchable):
                opening.append(prefix)
        if opening:
            if len(opening) > 1:
                _die("presentation.xml has ambiguous presentationml namespace prefixes")
            presentation_prefix = opening[0]
            break

    relationship_used = []
    for prefix in relationship_candidates:
        attr = _qualify(prefix, "id")
        if re.search(rf"\b{re.escape(attr)}\s*=", searchable):
            relationship_used.append(prefix)
    relationship_prefix = None
    if len(relationship_used) > 1:
        _die("presentation.xml has ambiguous relationship namespace prefixes")
    if len(relationship_used) == 1:
        relationship_prefix = relationship_used[0]
    elif not relationship_used and len(relationship_candidates) == 1:
        relationship_prefix = relationship_candidates[0]
    elif len(relationship_candidates) > 1:
        _die("presentation.xml has ambiguous relationship namespace prefixes")

    if presentation_prefix is None or relationship_prefix is None:
        _die("presentation.xml does not bind the presentationml and relationships namespaces")
    parsed_root = _parse_presentation(xml)
    target_local = "sldIdLst" if _sld_id_lst(parsed_root) is not None else "presentation"
    if not _prefix_in_scope(xml, relationship_prefix, RELATIONSHIP_NS, target_local):
        _die(
            "presentation.xml does not keep the relationships namespace prefix in scope for the slide list"
        )
    return presentation_prefix, relationship_prefix


def _sld_id_lst(root):
    return root.find(f"{{{PRESENTATION_NS}}}sldIdLst")


def _sld_id_open_tag(xml: str, sld_id_tag: str, rel_id_attr: str, rid: str):
    searchable = _mask_xml_comments(xml)
    return re.search(
        rf'<{re.escape(sld_id_tag)}\b[^>]*{re.escape(rel_id_attr)}="{re.escape(rid)}"[^>]*>',
        searchable,
    )


def _sld_id_close_end(xml: str, sld_id_tag: str, end: int) -> int | None:
    searchable = _mask_xml_comments(xml)
    close = re.search(rf"</{re.escape(sld_id_tag)}\s*>", searchable[end:])
    return end + close.end() if close else None


def _closing_tag(xml: str, tag: str) -> re.Match | None:
    searchable = _mask_xml_comments(xml)
    return re.search(rf"</{re.escape(tag)}\s*>", searchable)


def _self_closing_tag(xml: str, tag: str) -> re.Match | None:
    searchable = _mask_xml_comments(xml)
    return re.search(rf"<{re.escape(tag)}\b[^>]*/>", searchable)


def _sld_id_entry_end(xml: str, sld_id_tag: str, rel_id_attr: str, rid: str) -> int | None:
    open_tag = _sld_id_open_tag(xml, sld_id_tag, rel_id_attr, rid)
    if not open_tag:
        return None
    end = open_tag.end()
    if open_tag.group(0).endswith("/>"):
        return end
    return _sld_id_close_end(xml, sld_id_tag, end)


def _insert_sld_id_entry(
    xml: str,
    entry: str,
    after_rid: str | None,
    sld_id_lst_tag: str,
    sld_master_id_lst_tag: str,
    sld_id_tag: str,
    rel_id_attr: str,
) -> str:
    if after_rid:
        end = _sld_id_entry_end(xml, sld_id_tag, rel_id_attr, after_rid)
        if end is None:
            if _sld_id_open_tag(xml, sld_id_tag, rel_id_attr, after_rid) is None:
                _die(f"{after_rid} is not listed in <p:sldIdLst>")
            _die(f"unclosed <p:sldId> for {after_rid} in presentation.xml")
        return xml[:end] + entry + xml[end:]

    close = _closing_tag(xml, sld_id_lst_tag)
    if close:
        return xml[: close.start()] + entry + xml[close.start() :]
    self_closing = _self_closing_tag(xml, sld_id_lst_tag)
    if self_closing:
        opening = xml[self_closing.start() : self_closing.end() - 2].rstrip() + ">"
        return (
            xml[: self_closing.start()]
            + opening
            + entry
            + f"</{sld_id_lst_tag}>"
            + xml[self_closing.end() :]
        )
    master_close = _closing_tag(xml, sld_master_id_lst_tag)
    if master_close:
        return (
            xml[: master_close.end()]
            + f"<{sld_id_lst_tag}>{entry}</{sld_id_lst_tag}>"
            + xml[master_close.end() :]
        )
    _die("presentation.xml has no <p:sldIdLst> (or <p:sldMasterIdLst> to anchor a new one)")


def _precheck_registration(unpacked_dir: Path, after: str | None, dest: str) -> str | None:
    pres_path = unpacked_dir / "ppt" / "presentation.xml"
    if not pres_path.exists():
        _die(f"{pres_path} not found - is this an unpacked PPTX?")
    xml = pres_path.read_text(encoding="utf-8")
    root = _parse_presentation(xml)

    slides_dir = unpacked_dir / "ppt" / "slides"
    on_disk = sorted(slides_dir.glob("slide*.xml")) if slides_dir.is_dir() else []
    listed = slide_list_rids(root, PRESENTATION_NS, RELATIONSHIP_ID_ATTR)
    if on_disk and (listed is None or not listed):
        _die(
            "presentation.xml has no readable sldIdLst, so the "
            f"{len(on_disk)} slide(s) on disk cannot be matched against it. Refusing "
            "to add a slide - this is a parse failure, not an empty deck."
        )

    pres_prefix, rel_prefix = _presentation_prefixes(xml)
    sld_id_lst_tag = _qualify(pres_prefix, "sldIdLst")
    sld_master_id_lst_tag = _qualify(pres_prefix, "sldMasterIdLst")
    has_slot = bool(
        _closing_tag(xml, sld_id_lst_tag)
        or _self_closing_tag(xml, sld_id_lst_tag)
        or _closing_tag(xml, sld_master_id_lst_tag)
    )
    if not has_slot:
        _die("presentation.xml has no <p:sldIdLst> (or <p:sldMasterIdLst> to anchor a new one)")

    stale = []
    _content_types_path, content_types_text = _read_content_types(unpacked_dir)
    if f'PartName="/ppt/slides/{dest}"' in content_types_text:
        stale.append("[Content_Types].xml")
    _pres_rels_path, pres_rels_text = _read_presentation_rels(unpacked_dir)
    if _find_slide_relationship(pres_rels_text, dest):
        stale.append("presentation.xml.rels")
    if stale:
        _die(
            f"{dest} is still registered in {' and '.join(stale)} but absent from ppt/slides/ - "
            f"run clean.py first"
        )

    sld_id_tag = _qualify(pres_prefix, "sldId")
    rel_id_attr = _qualify(rel_prefix, "id")
    after_rid = None
    if after:
        after_rid = _rid_for_slide(unpacked_dir, after)
        if _sld_id_entry_end(xml, sld_id_tag, rel_id_attr, after_rid) is None:
            _die(f"{after} ({after_rid}) is not listed in <p:sldIdLst>")

    probe = f'<{sld_id_tag} id="0" {rel_id_attr}="precheck"/>'
    updated = _parse_presentation(
        _insert_sld_id_entry(
            xml,
            probe,
            after_rid,
            sld_id_lst_tag,
            sld_master_id_lst_tag,
            sld_id_tag,
            rel_id_attr,
        )
    )
    original_lst = _sld_id_lst(root)
    original_entries = (
        original_lst.findall(f"{{{PRESENTATION_NS}}}sldId") if original_lst is not None else []
    )
    updated_lists = updated.findall(f"{{{PRESENTATION_NS}}}sldIdLst")
    updated_entries = (
        updated_lists[0].findall(f"{{{PRESENTATION_NS}}}sldId")
        if len(updated_lists) == 1
        else []
    )
    original_ids = [
        (entry.get("id"), entry.get(RELATIONSHIP_ID_ATTR)) for entry in original_entries
    ]
    updated_ids = [
        (entry.get("id"), entry.get(RELATIONSHIP_ID_ATTR)) for entry in updated_entries
    ]
    probe_index = next(
        (i for i, pair in enumerate(updated_ids) if pair[1] == "precheck"), None
    )
    if (
        len(updated_lists) != 1
        or probe_index is None
        or updated_ids[:probe_index] + updated_ids[probe_index + 1 :] != original_ids
        or len(updated_ids) != len(original_ids) + 1
    ):
        _die("presentation.xml cannot register a new slide in its slide list")
    return after_rid


def _register_slide(unpacked_dir: Path, dest: str, source_desc: str, after_rid: str | None) -> None:
    _add_to_content_types(unpacked_dir, dest)
    rid = _add_to_presentation_rels(unpacked_dir, dest)
    slide_id = _get_next_slide_id(unpacked_dir)
    pos, total = _insert_into_sld_id_lst(unpacked_dir, slide_id, rid, after_rid)

    _count_slide_in_app_properties(unpacked_dir, pos)

    print(f"Created ppt/slides/{dest} from {source_desc}")
    print(
        f'Inserted <p:sldId id="{slide_id}" r:id="{rid}"/> into <p:sldIdLst> '
        f"at position {pos} of {total}"
    )


def _count_slide_in_app_properties(unpacked_dir: Path, position: int) -> None:
    path = unpacked_dir / "docProps" / "app.xml"
    if not path.is_file():
        return
    try:
        dom = defusedxml.minidom.parse(str(path))
        slides = _only_child(dom.documentElement, "Slides")
        was = int(slides.firstChild.data)
        if not _add_slide_title(dom, was, position):
            return
    except (AttributeError, LookupError, ValueError, TypeError, OSError, ExpatError, DefusedXmlException):
        return  
    slides.firstChild.data = str(was + 1)
    path.write_bytes(dom.toxml(encoding="UTF-8", standalone=dom.standalone))


def _add_slide_title(dom, was: int, position: int) -> bool:
    heading_pairs = _only_child(dom.documentElement, "HeadingPairs")
    titles_of_parts = _only_child(dom.documentElement, "TitlesOfParts")
    if heading_pairs is None and titles_of_parts is None:
        return True
    headings, titles = _only_child(heading_pairs, "vector"), _only_child(titles_of_parts, "vector")
    pairs = [v.getElementsByTagName("*")[0] for v in _elements(headings)]
    names = [n.firstChild.data if n.firstChild else "" for n in pairs[0::2]]
    counts = pairs[1::2]
    sizes = [int(c.firstChild.data) for c in counts]
    entries = _elements(titles)
    consistent = (
        int(headings.getAttribute("size")) == 2 * len(counts) == len(_elements(headings))
        and int(titles.getAttribute("size")) == len(entries) == sum(sizes)
    )
    titled = [i for i, name in enumerate(names) if name == "Slide Titles"]
    as_long = [i for i in titled or range(len(sizes)) if sizes[i] == was > 0]
    if not consistent or len(as_long) != 1:
        return False
    (group,) = as_long

    title = entries[0].cloneNode(False)
    title.appendChild(dom.createTextNode(f"Slide {was + 1}"))
    at = sum(sizes[:group]) + min(position - 1, was)
    titles.insertBefore(title, entries[at] if at < len(entries) else None)
    titles.setAttribute("size", str(len(entries) + 1))
    counts[group].firstChild.data = str(was + 1)
    return True


def _elements(node) -> list:
    return [c for c in node.childNodes if c.nodeType == c.ELEMENT_NODE]


def _only_child(node, local_name: str):
    found = [c for c in _elements(node) if c.localName == local_name] if node else []
    return found[0] if len(found) == 1 else None


def _add_to_content_types(unpacked_dir: Path, dest: str) -> None:
    content_types_path, content_types = _read_content_types(unpacked_dir)

    new_override = f'<Override PartName="/ppt/slides/{dest}" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>'

    if f'PartName="/ppt/slides/{dest}"' not in content_types:
        content_types = content_types.replace(
            CONTENT_TYPES_CLOSING_TAG, f"  {new_override}\n{CONTENT_TYPES_CLOSING_TAG}"
        )
        content_types_path.write_text(content_types, encoding="utf-8")


def _add_to_presentation_rels(unpacked_dir: Path, dest: str) -> str:
    pres_rels_path, pres_rels = _read_presentation_rels(unpacked_dir)

    existing = _find_slide_relationship(pres_rels, dest)
    if existing:
        return existing

    pres_xml = (unpacked_dir / "ppt" / "presentation.xml").read_text(encoding="utf-8")
    _pres_prefix, rel_prefix = _presentation_prefixes(pres_xml)
    rel_id_attr = _qualify(rel_prefix, "id")
    used = {int(n) for n in re.findall(r'\bId="rId(\d+)"', pres_rels)}
    used |= {int(n) for n in re.findall(rf'\b{re.escape(rel_id_attr)}="rId(\d+)"', pres_xml)}
    rid = f"rId{max(used) + 1 if used else 1}"

    new_rel = f'<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/{dest}"/>'
    updated = pres_rels.replace(
        RELATIONSHIPS_CLOSING_TAG, f"  {new_rel}\n{RELATIONSHIPS_CLOSING_TAG}"
    )
    if updated == pres_rels or new_rel not in updated:
        _die(
            "ppt/_rels/presentation.xml.rels is missing its closing </Relationships> tag; "
            "refusing to add a slide"
        )
    pres_rels_path.write_text(updated, encoding="utf-8")

    return rid


def _find_slide_relationship(pres_rels: str, slide_name: str) -> str | None:
    for m in re.finditer(r"<Relationship\b[^>]*>", pres_rels):
        element = m.group(0)
        if re.search(rf'Target="(?:/ppt/)?slides/{re.escape(slide_name)}"', element):
            id_match = re.search(r'\bId="([^"]+)"', element)
            if id_match:
                return id_match.group(1)
    return None


def _get_next_slide_id(unpacked_dir: Path) -> int:
    pres_content = (unpacked_dir / "ppt" / "presentation.xml").read_text(encoding="utf-8")
    root = _parse_presentation(pres_content)
    sld_id_lst = _sld_id_lst(root)
    used = set()
    if sld_id_lst is not None:
        for sld_id in sld_id_lst.findall(f"{{{PRESENTATION_NS}}}sldId"):
            value = sld_id.get("id", "")
            if re.fullmatch(r"\d+", value):
                used.add(int(value))

    candidate = max((i for i in used if i >= SLIDE_ID_MIN), default=SLIDE_ID_MIN - 1) + 1
    if candidate <= SLIDE_ID_MAX and candidate not in used:
        return candidate
    for i in range(SLIDE_ID_MIN, SLIDE_ID_MAX + 1):
        if i not in used:
            return i
    _die("no slide id available in [256, 2147483647] - the deck is full")


def _insert_into_sld_id_lst(
    unpacked_dir: Path, slide_id: int, rid: str, after_rid: str | None = None
) -> tuple[int, int]:
    pres_path = unpacked_dir / "ppt" / "presentation.xml"
    xml = pres_path.read_text(encoding="utf-8")
    pres_prefix, rel_prefix = _presentation_prefixes(xml)
    sld_id_lst_tag = _qualify(pres_prefix, "sldIdLst")
    sld_master_id_lst_tag = _qualify(pres_prefix, "sldMasterIdLst")
    sld_id_tag = _qualify(pres_prefix, "sldId")
    rel_id_attr = _qualify(rel_prefix, "id")
    entry = f'<{sld_id_tag} id="{slide_id}" {rel_id_attr}="{rid}"/>'

    searchable = _mask_xml_comments(xml)
    if f'{rel_id_attr}="{rid}"' in searchable:
        _die(f"presentation.xml already references {rid}; refusing to add a duplicate")

    original_xml = xml
    xml = _insert_sld_id_entry(
        xml,
        entry,
        after_rid,
        sld_id_lst_tag,
        sld_master_id_lst_tag,
        sld_id_tag,
        rel_id_attr,
    )
    if xml == original_xml:
        _die("presentation.xml did not take the new slide entry - refusing to write it")

    updated = _parse_presentation(xml)
    updated_lst = _sld_id_lst(updated)
    entries = updated_lst.findall(f"{{{PRESENTATION_NS}}}sldId") if updated_lst is not None else []
    position = next(
        (i for i, e in enumerate(entries, 1) if e.get(RELATIONSHIP_ID_ATTR) == rid), None
    )
    if position is None:
        _die("presentation.xml does not list the new slide after insertion - refusing to write it")
    pres_path.write_text(xml, encoding="utf-8")
    return position, len(entries)


def _rid_for_slide(unpacked_dir: Path, slide_name: str) -> str:
    pres_rels_path = unpacked_dir / "ppt" / "_rels" / "presentation.xml.rels"
    rid = _find_slide_relationship(pres_rels_path.read_text(encoding="utf-8"), slide_name)
    if not rid:
        _die(f"{slide_name} has no relationship in presentation.xml.rels")
    return rid


def add_slide(unpacked_dir: Path, source: str, after: str | None = None) -> str:
    refuse_package_symlinks(unpacked_dir)
    source_type, layout_file = parse_source(source)
    if source_type == "layout" and layout_file is not None:
        return create_slide_from_layout(unpacked_dir, layout_file, after)
    return duplicate_slide(unpacked_dir, source, after)


def add_slide_to_package(
    package: Path, source: str, after: str | None = None, output: Path | None = None
) -> str:
    out = output or package
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        with zipfile.ZipFile(package) as zf:
            safe_extract(zf, tmp_path)
        dest = add_slide(tmp_path, source, after)
        rezip(tmp_path, out)
    print(f"Wrote {out} - the new slide is ppt/slides/{dest} inside it (unpack to edit its content)")
    return dest


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Add a slide to a PPTX: duplicate a slide or instantiate a layout. "
        "Registers content types, relationships, and <p:sldIdLst>."
    )
    parser.add_argument("target", help="Unpacked PPTX directory OR a .pptx/.potx file")
    parser.add_argument(
        "source",
        help="slideN.xml to duplicate, or slideLayoutN.xml to create from a layout "
        "(list layouts with: ls <dir>/ppt/slideLayouts/)",
    )
    parser.add_argument(
        "--after",
        metavar="SLIDE",
        help="insert after this slide, e.g. slide2.xml (default: append at the end)",
    )
    parser.add_argument(
        "-o",
        "--output",
        help="output file (only with a .pptx/.potx target; default: rewrite the input in place)",
    )
    args = parser.parse_args()

    target = Path(args.target)
    if target.is_dir():
        if args.output:
            parser.error("--output is only valid for .pptx/.potx input; a directory is modified in place")
        try:
            add_slide(target, args.source, args.after)
        except (OSError, ValueError) as e:
            _die(str(e))
    elif target.is_file() and target.suffix.lower() in (".pptx", ".potx"):
        try:
            add_slide_to_package(target, args.source, args.after, Path(args.output) if args.output else None)
        except (OSError, ValueError, zipfile.BadZipFile) as e:
            _die(str(e))
    else:
        _die(f"{target} is neither a directory nor a .pptx/.potx file")


if __name__ == "__main__":
    main()
