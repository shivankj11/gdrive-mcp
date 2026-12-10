"""Google Slides element tools: shapes, table structure, formatting, images and Sheets charts.

slides.py owns reading, slide-level edits, text and comments; this module edits the elements on a
slide and shares its helpers. Elements are addressed by the `id`s read_presentation returns.
Geometry is in points (1 pt = 12,700 EMU) measured from the slide's top-left corner, the same
units read_presentation(geometry=true) reports.

Slides cannot change a slide's layout, apply a theme or copy a slide in from another deck: its API
has no request for any of them (`layoutObjectId` and `masterObjectId` are read-only), so there are
no tools for them here.
"""

from __future__ import annotations

import re
import uuid
from urllib.parse import urlparse

from gdrive_mcp.clients import sheets
from gdrive_mcp.errors import api_errors
from gdrive_mcp.guard import preview_response
from gdrive_mcp.ids import parse_ref
from gdrive_mcp.tools.docs import _hex_to_rgb
from gdrive_mcp.tools.slides import (
    _EMU_PER_PT,
    _batch,
    _clip,
    _geometry,
    _get,
    _pick_slide,
    _pt,
    _slide_text,
    _text_of,
    _walk,
)

_KINDS = (
    ("shape", "shape"), ("table", "table"), ("image", "image"), ("sheetsChart", "chart"),
    ("line", "line"), ("video", "video"), ("wordArt", "word art"), ("elementGroup", "group"),
)
_ALIGNMENTS = ("START", "CENTER", "END", "JUSTIFIED")
_TABLE_ACTIONS = (
    "insert_rows", "insert_columns", "delete_rows", "delete_columns",
    "merge_cells", "unmerge_cells", "set_column_width",
)
_MAX_TABLE_INSERT = 20  # insertTableRows/insertTableColumns' documented per-request limit
_MIN_COLUMN_WIDTH = 32  # points; Slides rejects narrower columns (406,400 EMU)
_MAX_URL_BYTES = 2048  # createImage/replaceImage's documented URL limit


def _new_id() -> str:
    """A client-chosen object id, so a created element can be written to in the same batch."""
    return f"gmcp_{uuid.uuid4().hex}"


def _locate(slide_list: list, object_id: str) -> tuple[int, dict, dict, bool]:
    """(1-based slide number, slide, element, whether it sits inside a group)."""
    for number, s in enumerate(slide_list, start=1):
        for el in s.get("pageElements", []):
            if el["objectId"] == object_id:
                return number, s, el, False
            for child in _walk(el.get("elementGroup", {}).get("children", [])):
                if child["objectId"] == object_id:
                    return number, s, child, True
    if any(s["objectId"] == object_id for s in slide_list):
        raise RuntimeError(f"{object_id!r} is a slide, not an element on one (use the slide tools for slides)")
    raise RuntimeError(f"no page element with id {object_id!r} on any slide (ids come from read_presentation)")


def _kind(el: dict) -> str:
    return next((label for key, label in _KINDS if key in el), "element")


def _element_text(el: dict) -> str:
    return _slide_text({"pageElements": [el]})


def _box_props(page_id: str, x: float | None, y: float | None, width: float | None, height: float | None) -> dict:
    """elementProperties for a new element; position and size are each optional, as a pair."""
    if (x is None) != (y is None):
        raise RuntimeError("pass x and y together")
    if (width is None) != (height is None):
        raise RuntimeError("pass width and height together")
    if width is not None and (width <= 0 or height <= 0):
        raise RuntimeError("width and height must be greater than 0 points")
    props: dict = {"pageObjectId": page_id}
    if width is not None:
        props["size"] = {"width": {"magnitude": width, "unit": "PT"}, "height": {"magnitude": height, "unit": "PT"}}
    if x is not None:
        props["transform"] = {"scaleX": 1, "scaleY": 1, "translateX": x, "translateY": y, "unit": "PT"}
    return props


def _box(x: float | None, y: float | None, width: float | None, height: float | None) -> dict:
    return {k: v for k, v in {"x": x, "y": y, "width": width, "height": height}.items() if v is not None}


def _image_url(url: str) -> str:
    url = url.strip()
    if urlparse(url).scheme not in ("http", "https"):
        raise RuntimeError(f"url must be a public http(s) address, got {url[:80]!r}")
    if len(url.encode("utf-8")) > _MAX_URL_BYTES:
        raise RuntimeError(f"url is longer than Slides' {_MAX_URL_BYTES}-byte limit")
    return url


def _gate_or_dry_run(action: str, impact: dict, confirm: bool, dry_run: bool, destructive: bool) -> dict | None:
    if dry_run:
        return {"dry_run": True, "action": action, **impact}
    if destructive and not confirm:
        return preview_response(action, impact)
    return None


# ---- shapes ---------------------------------------------------------------------------------

@api_errors
def create_shape(
    item: str,
    slide: str,
    x: float,
    y: float,
    width: float,
    height: float,
    shape_type: str = "TEXT_BOX",
    text: str | None = None,
    dry_run: bool = False,
) -> dict:
    """Add a text box or shape to a slide of a Google Slides presentation (item = URL or ID).

    `slide` is a 1-based number (e.g. "3") or a slide id from read_presentation. `x`/`y` place the
    shape's top-left corner and `width`/`height` size it, in points from the slide's top-left
    (read_presentation's `page_size` is the slide's size; a 16:9 deck is 720 x 405).
    `shape_type` is TEXT_BOX (the default) or another Slides shape type such as RECTANGLE,
    ROUND_RECTANGLE, ELLIPSE, TRIANGLE, RIGHT_ARROW, STAR_5 or CLOUD. `text`, if given, is
    written into the new shape; a "\\n" starts a new paragraph. Returns the new element's
    `object_id`, usable with set_shape_text, format_slide_element and the other element tools.

    Nothing existing is changed, so this is not gated. dry_run=true reports the plan without
    writing.
    """
    kind = shape_type.strip().upper()
    if not re.fullmatch(r"[A-Z][A-Z0-9_]*", kind) or kind == "TYPE_UNSPECIFIED":
        raise RuntimeError(f"shape_type must be a Slides shape type such as TEXT_BOX or RECTANGLE, got {shape_type!r}")
    pid, pres = _get(item)
    index, picked = _pick_slide(pres.get("slides", []), slide)
    props = _box_props(picked["objectId"], x, y, width, height)
    plan = {
        "slide_number": index + 1,
        "slide_id": picked["objectId"],
        "shape_type": kind,
        **_box(x, y, width, height),
        "text": _clip(text) if text else None,
    }
    if dry_run:
        return {"dry_run": True, "action": "create_shape", **plan}
    oid = _new_id()
    requests: list[dict] = [{"createShape": {"objectId": oid, "shapeType": kind, "elementProperties": props}}]
    if text:
        requests.append({"insertText": {"objectId": oid, "insertionIndex": 0, "text": text}})
    _batch(pid, requests, pres)
    return {"presentation_id": pid, "object_id": oid, **plan}


@api_errors
def move_resize_element(
    item: str,
    object_id: str,
    x: float | None = None,
    y: float | None = None,
    width: float | None = None,
    height: float | None = None,
    dry_run: bool = False,
) -> dict:
    """Move and/or resize one element on a slide of a Google Slides presentation (item = URL or ID).

    `object_id` is an element id from read_presentation: a shape, text box, image, chart, line,
    table or group. `x`/`y` set its top-left corner and `width`/`height` its size, in points from
    the slide's top-left; leave any out to keep its current value. read_presentation with
    geometry=true shows where everything is now.

    A rotated element can be moved but not resized. A table can be moved but not scaled: change
    its column widths with edit_slide_table. An element inside a group moves with its group, so
    move the group instead. Nothing is lost, so this is not gated; dry_run=true reports the before
    and after without writing.
    """
    if all(v is None for v in (x, y, width, height)):
        raise RuntimeError("nothing to change: pass at least one of x, y, width, height")
    for name, v in (("width", width), ("height", height)):
        if v is not None and v <= 0:
            raise RuntimeError(f"{name} must be greater than 0 points")
    pid, pres = _get(item)
    number, _, el, grouped = _locate(pres.get("slides", []), object_id)
    if grouped:
        raise RuntimeError(f"{object_id!r} is inside a group, so it moves with the group: move the group instead")
    before = _geometry(el)
    resizing = width is not None or height is not None
    if resizing:
        if "table" in el:
            raise RuntimeError(f"{object_id!r} is a table: move it here, but set its column widths with edit_slide_table")
        if before["rotated"]:
            raise RuntimeError(f"{object_id!r} is rotated, so it can be moved but not resized here")
        if before["width"] is None:
            raise RuntimeError(f"{object_id!r} has no size of its own to scale (it is a {_kind(el)})")

    t = dict(el.get("transform") or {"scaleX": 1, "scaleY": 1})
    to_pt = 1.0 if t.get("unit") == "PT" else 1 / _EMU_PER_PT
    transform = {
        "scaleX": t.get("scaleX", 0.0),
        "scaleY": t.get("scaleY", 0.0),
        "shearX": t.get("shearX", 0.0),
        "shearY": t.get("shearY", 0.0),
        "translateX": x if x is not None else t.get("translateX", 0.0) * to_pt,
        "translateY": y if y is not None else t.get("translateY", 0.0) * to_pt,
        "unit": "PT",
    }
    # The visual size is the intrinsic size times the scale, so resizing rescales.
    for axis, wanted, dim in (("X", width, "width"), ("Y", height, "height")):
        if wanted is None:
            continue
        intrinsic = _pt(el["size"].get(dim))
        if intrinsic == 0:
            raise RuntimeError(f"{object_id!r} has no {dim} to scale (a straight line, for instance)")
        transform[f"scale{axis}"] = wanted / intrinsic

    after = {
        "x": transform["translateX"],
        "y": transform["translateY"],
        "width": width if width is not None else before["width"],
        "height": height if height is not None else before["height"],
    }
    plan = {
        "slide_number": number,
        "object_id": object_id,
        "before": {k: before[k] for k in ("x", "y", "width", "height")},
        "after": after,
    }
    if dry_run:
        return {"dry_run": True, "action": "move_resize_element", **plan}
    request = {"updatePageElementTransform": {"objectId": object_id, "applyMode": "ABSOLUTE", "transform": transform}}
    _batch(pid, [request], pres)
    return {"presentation_id": pid, "updated": True, **plan}


@api_errors
def delete_element(item: str, object_id: str, confirm: bool = False, dry_run: bool = False) -> dict:
    """Delete one element from a slide of a Google Slides presentation (item = URL or ID).

    `object_id` is an element id from read_presentation: a shape, text box, placeholder, table,
    image, chart, line or group (deleting a group deletes everything in it). To remove a whole
    slide use delete_slide; to empty a shape but keep it use set_shape_text with "".

    dry_run=true reports exactly what would be removed without writing. This tool is destructive:
    without confirm=true it returns a preview of the element (its kind and text) and deletes
    nothing.
    """
    pid, pres = _get(item)
    number, _, el, _ = _locate(pres.get("slides", []), object_id)
    impact = {
        "slide_number": number,
        "object_id": object_id,
        "kind": _kind(el),
        "elements": sum(1 for _ in _walk([el])),
        "deletes_text": _clip(_element_text(el)),
    }
    if (early := _gate_or_dry_run("delete_element", impact, confirm, dry_run, destructive=True)) is not None:
        return early
    _batch(pid, [{"deleteObject": {"objectId": object_id}}], pres)
    return {"presentation_id": pid, "deleted": True, **impact}


# ---- tables ---------------------------------------------------------------------------------

def _merges(table: dict) -> list[tuple[int, int, int, int]]:
    """(row, column, row_span, column_span) of every merged cell in a table."""
    out = []
    for r, row in enumerate(table.get("tableRows", [])):
        for c, cell in enumerate(row.get("tableCells", [])):
            rs, cs = cell.get("rowSpan", 1), cell.get("columnSpan", 1)
            if rs > 1 or cs > 1:
                out.append((r, c, rs, cs))
    return out


def _cell_texts(table: dict, rows: range, cols: range) -> list[str]:
    grid = table.get("tableRows", [])
    texts = []
    for r in rows:
        cells = grid[r].get("tableCells", []) if r < len(grid) else []
        for c in cols:
            if c < len(cells) and (t := _text_of(cells[c].get("text"))):
                texts.append(t)
    return texts


@api_errors
def edit_slide_table(
    item: str,
    object_id: str,
    action: str,
    row: int | None = None,
    column: int | None = None,
    count: int = 1,
    row_span: int | None = None,
    column_span: int | None = None,
    width: float | None = None,
    confirm: bool = False,
    dry_run: bool = False,
) -> dict:
    """Change the structure of a table on a slide of a Google Slides presentation (item = URL or ID).

    `object_id` is a table's id from read_presentation; rows and columns are 0-based. `action` is:
    - insert_rows: add `count` (1-20) empty rows so the first new one is row `row` (pass the row
      count to append at the bottom). insert_columns does the same with `column`.
    - delete_rows: remove `count` rows starting at `row`. delete_columns does the same with
      `column`. Rows or columns that cross a merged cell are refused (unmerge it first), as is
      deleting every row or column (use delete_element for the whole table).
    - merge_cells: merge the block of `row_span` x `column_span` cells whose top-left is
      `row`/`column`. Their text is joined into the top-left cell.
    - unmerge_cells: split the merged cell at `row`/`column` (or every merged cell in the block,
      if `row_span`/`column_span` are given).
    - set_column_width: set column `column` (or every column, if it is left out) to `width`
      points, at least 32.
    Set cell text with set_shape_text and style cells with format_slide_element.

    dry_run=true reports the change without writing. Deleting rows or columns that hold text, or
    merging cells that would join text, is destructive: without confirm=true it returns a preview
    of the text affected and writes nothing. Other changes lose nothing and need no confirmation.
    """
    action = action.strip().lower()
    if action not in _TABLE_ACTIONS:
        raise RuntimeError(f"unknown action {action!r}: use one of {', '.join(_TABLE_ACTIONS)}")
    given = {
        name for name, v in
        (("row", row), ("column", column), ("row_span", row_span), ("column_span", column_span), ("width", width))
        if v is not None
    }
    allowed = {
        "insert_rows": {"row"}, "delete_rows": {"row"},
        "insert_columns": {"column"}, "delete_columns": {"column"},
        "merge_cells": {"row", "column", "row_span", "column_span"},
        "unmerge_cells": {"row", "column", "row_span", "column_span"},
        "set_column_width": {"column", "width"},
    }[action]
    if stray := sorted(given - allowed):
        raise RuntimeError(f"{action} does not take {', '.join(stray)}")

    pid, pres = _get(item)
    number, _, el, _ = _locate(pres.get("slides", []), object_id)
    if "table" not in el:
        raise RuntimeError(f"{object_id!r} is a {_kind(el)}, not a table")
    table = el["table"]
    n_rows = table.get("rows", len(table.get("tableRows", [])))
    n_cols = table.get("columns", 0)
    base = {"slide_number": number, "object_id": object_id, "action": action, "table_size": f"{n_rows}x{n_cols}"}
    requests: list[dict] = []
    destructive = False

    if action in ("insert_rows", "insert_columns", "delete_rows", "delete_columns"):
        rows_axis = action.endswith("rows")
        at, limit, name = (row, n_rows, "row") if rows_axis else (column, n_cols, "column")
        if at is None:
            raise RuntimeError(f"{action} needs `{name}`")
        inserting = action.startswith("insert")
        if inserting:
            if not 1 <= count <= _MAX_TABLE_INSERT:
                raise RuntimeError(f"count must be between 1 and {_MAX_TABLE_INSERT}")
            if not 0 <= at <= limit:
                raise RuntimeError(f"{name} {at} is out of range: this table has {limit} {name}s, so use 0-{limit}")
            # Insert above the cell now at `at`, or below the last one to append.
            ref, below = (at, False) if at < limit else (limit - 1, True)
            loc = {"rowIndex": ref, "columnIndex": 0} if rows_axis else {"rowIndex": 0, "columnIndex": ref}
            key = "insertTableRows" if rows_axis else "insertTableColumns"
            requests.append({key: {"tableObjectId": object_id, "cellLocation": loc, "insertBelow": below, "number": count}})
            plan = {**base, name: at, "count": count}
        else:
            if count < 1 or at < 0 or at + count > limit:
                raise RuntimeError(f"{name}s {at}-{at + count - 1} are out of range: this table has {limit} {name}s")
            if count == limit:
                raise RuntimeError(f"that would delete every {name}, and with it the table: use delete_element")
            band = range(at, at + count)
            for r, c, rs, cs in _merges(table):
                start, span = (r, rs) if rows_axis else (c, cs)
                if start < band.stop and start + span > band.start:
                    raise RuntimeError(f"a merged cell at row {r}, column {c} crosses those {name}s: unmerge it first")
            texts = _cell_texts(table, band, range(n_cols)) if rows_axis else _cell_texts(table, range(n_rows), band)
            destructive = bool(texts)
            key = "deleteTableRow" if rows_axis else "deleteTableColumn"
            loc = {"rowIndex": at, "columnIndex": 0} if rows_axis else {"rowIndex": 0, "columnIndex": at}
            # Each delete shifts the rest up (or left), so the same index is deleted `count` times.
            requests.extend({key: {"tableObjectId": object_id, "cellLocation": loc}} for _ in band)
            plan = {**base, name: at, "count": count, "deletes_text": _clip("\n".join(texts))}

    elif action in ("merge_cells", "unmerge_cells"):
        if row is None or column is None:
            raise RuntimeError(f"{action} needs `row` and `column`")
        head = next(((rs, cs) for r, c, rs, cs in _merges(table) if (r, c) == (row, column)), None)
        if action == "unmerge_cells" and row_span is None and column_span is None:
            if head is None:
                raise RuntimeError(f"the cell at row {row}, column {column} is not merged")
            row_span, column_span = head
        row_span = 1 if row_span is None else row_span
        column_span = 1 if column_span is None else column_span
        if row_span < 1 or column_span < 1:
            raise RuntimeError("row_span and column_span must be at least 1")
        if row < 0 or column < 0 or row + row_span > n_rows or column + column_span > n_cols:
            raise RuntimeError(f"that block runs outside the {n_rows}x{n_cols} table")
        span = {"location": {"rowIndex": row, "columnIndex": column}, "rowSpan": row_span, "columnSpan": column_span}
        plan = {**base, "row": row, "column": column, "row_span": row_span, "column_span": column_span}
        if action == "merge_cells":
            if row_span * column_span < 2:
                raise RuntimeError("a merge needs at least two cells: set row_span and/or column_span above 1")
            joined = _cell_texts(table, range(row, row + row_span), range(column, column + column_span))
            destructive = len(joined) > 1
            plan["joins_text"] = _clip("\n".join(joined))
            requests.append({"mergeTableCells": {"objectId": object_id, "tableRange": span}})
        else:
            requests.append({"unmergeTableCells": {"objectId": object_id, "tableRange": span}})

    else:  # set_column_width
        if width is None:
            raise RuntimeError("set_column_width needs `width` in points")
        if width < _MIN_COLUMN_WIDTH:
            raise RuntimeError(f"width must be at least {_MIN_COLUMN_WIDTH} points (Slides' minimum)")
        if column is not None and not 0 <= column < n_cols:
            raise RuntimeError(f"column {column} is out of range: this table has {n_cols} columns")
        update: dict = {
            "objectId": object_id,
            "tableColumnProperties": {"columnWidth": {"magnitude": width, "unit": "PT"}},
            "fields": "columnWidth",
        }
        if column is not None:
            update["columnIndices"] = [column]
        requests.append({"updateTableColumnProperties": update})
        widths = [_pt(c.get("columnWidth")) for c in table.get("tableColumns", [])]
        before = widths[column] if column is not None and column < len(widths) else widths
        plan = {**base, "column": column, "width": width, "before": before}

    if (early := _gate_or_dry_run("edit_slide_table", plan, confirm, dry_run, destructive)) is not None:
        return early
    _batch(pid, requests, pres)
    return {"presentation_id": pid, "updated": True, **plan}


# ---- formatting -----------------------------------------------------------------------------

def _full_text(text: dict | None) -> str:
    """Everything that occupies a text index (runs and auto text), with the final newline."""
    return "".join(
        te["textRun"].get("content", "") if "textRun" in te else te["autoText"].get("content", "")
        for te in (text or {}).get("textElements", [])
        if "textRun" in te or "autoText" in te
    )


def _u16(s: str) -> int:
    """Length in UTF-16 code units, the unit Slides text indexes count in."""
    return len(s.encode("utf-16-le")) // 2


def _occurrences(text: str, match: str) -> list[dict]:
    ranges, start = [], 0
    while (i := text.find(match, start)) != -1:
        lo = _u16(text[:i])
        ranges.append({"type": "FIXED_RANGE", "startIndex": lo, "endIndex": lo + _u16(match)})
        start = i + len(match)
    return ranges


@api_errors
def format_slide_element(
    item: str,
    object_id: str,
    row: int | None = None,
    column: int | None = None,
    match: str | None = None,
    bold: bool | None = None,
    italic: bool | None = None,
    underline: bool | None = None,
    font_family: str | None = None,
    font_size: float | None = None,
    color: str | None = None,
    alignment: str | None = None,
    fill_color: str | None = None,
    dry_run: bool = False,
) -> dict:
    """Format the text and fill of a shape, text box or table on a slide (item = URL or ID).

    `object_id` is an element id from read_presentation. Text: `bold`, `italic` and `underline`
    are tri-state (true sets, false clears, unset leaves as-is); `font_family` is any font from
    Slides' font menu or Google Fonts; `font_size` is in points; `color` is a hex colour such as
    '#1A73E8'. `alignment` (START, CENTER, END or JUSTIFIED) aligns paragraphs. `fill_color` (hex)
    fills the shape's background, or the cells' background in a table.

    The whole text is styled unless `match` is given: a literal, case-sensitive substring within
    one paragraph, whose every occurrence is styled (with `alignment` applying to the paragraphs
    that contain one). `fill_color` always covers the whole shape or cell. For a table, pass a
    0-based `row` and/or `column` to target one cell, one row or one column; pass neither for
    every cell. An empty shape or cell has no text to style, so only its fill can be set.

    Text is left untouched, so this is not gated. dry_run=true reports what would be styled
    without writing.
    """
    text_style: dict = {}
    fields: list[str] = []
    applied: dict = {}
    for name, field, value in (("bold", "bold", bold), ("italic", "italic", italic), ("underline", "underline", underline)):
        if value is not None:
            text_style[field] = value
            fields.append(field)
            applied[name] = value
    if font_family is not None:
        if not font_family.strip():
            raise RuntimeError("font_family must be a font name such as 'Roboto'")
        text_style["fontFamily"] = font_family.strip()
        fields.append("fontFamily")
        applied["font_family"] = font_family.strip()
    if font_size is not None:
        if font_size <= 0:
            raise RuntimeError("font_size must be greater than 0 points")
        text_style["fontSize"] = {"magnitude": font_size, "unit": "PT"}
        fields.append("fontSize")
        applied["font_size"] = font_size
    if color is not None:
        text_style["foregroundColor"] = {"opaqueColor": {"rgbColor": _hex_to_rgb(color)}}
        fields.append("foregroundColor")
        applied["color"] = color.strip()
    if alignment is not None:
        if alignment.strip().upper() not in _ALIGNMENTS:
            raise RuntimeError(f"alignment must be one of {', '.join(_ALIGNMENTS)}, got {alignment!r}")
        applied["alignment"] = alignment.strip().upper()
    fill = {"solidFill": {"color": {"rgbColor": _hex_to_rgb(fill_color)}}} if fill_color is not None else None
    if fill_color is not None:
        applied["fill_color"] = fill_color.strip()
    if not applied:
        raise RuntimeError(
            "nothing to format: pass at least one of bold, italic, underline, font_family, font_size, "
            "color, alignment, fill_color"
        )
    if match is not None:
        if not match:
            raise RuntimeError("match must be a non-empty string")
        if "\n" in match:
            raise RuntimeError("match cannot span paragraphs; format one paragraph's text at a time")
        if not text_style and alignment is None:
            raise RuntimeError("match selects text, so pass a text option (fill_color always covers the whole shape)")

    pid, pres = _get(item)
    number, _, el, _ = _locate(pres.get("slides", []), object_id)
    # (cellLocation or None, full text) for each target holding text.
    targets: list[tuple[dict | None, str]] = []
    requests: list[dict] = []
    cells = None
    if "table" in el:
        table = el["table"]
        n_rows = table.get("rows", len(table.get("tableRows", [])))
        n_cols = table.get("columns", 0)
        if row is not None and not 0 <= row < n_rows:
            raise RuntimeError(f"row {row} is out of range: this table has {n_rows} rows")
        if column is not None and not 0 <= column < n_cols:
            raise RuntimeError(f"column {column} is out of range: this table has {n_cols} columns")
        rows = [row] if row is not None else range(n_rows)
        cols = [column] if column is not None else range(n_cols)
        grid = table.get("tableRows", [])
        for r in rows:
            for c in cols:
                cell = grid[r]["tableCells"][c] if r < len(grid) and c < len(grid[r].get("tableCells", [])) else {}
                targets.append(({"rowIndex": r, "columnIndex": c}, _full_text(cell.get("text"))))
        cells = len(targets)
        if fill is not None:
            update: dict = {
                "objectId": object_id,
                "tableCellProperties": {"tableCellBackgroundFill": fill},
                "fields": "tableCellBackgroundFill.solidFill.color",
            }
            if row is not None or column is not None:
                update["tableRange"] = {
                    "location": {"rowIndex": row or 0, "columnIndex": column or 0},
                    "rowSpan": 1 if row is not None else n_rows,
                    "columnSpan": 1 if column is not None else n_cols,
                }
            requests.append({"updateTableCellProperties": update})
    elif "shape" in el:
        if row is not None or column is not None:
            raise RuntimeError(f"{object_id!r} is not a table, so row and column do not apply")
        targets.append((None, _full_text(el["shape"].get("text"))))
        if fill is not None:
            requests.append({"updateShapeProperties": {
                "objectId": object_id,
                "shapeProperties": {"shapeBackgroundFill": fill},
                "fields": "shapeBackgroundFill.solidFill.color",
            }})
    else:
        raise RuntimeError(f"{object_id!r} is a {_kind(el)}: only shapes, text boxes and tables can be formatted")

    occurrences = 0
    empty = 0
    if text_style or alignment is not None:
        for loc, full in targets:
            if not full.rstrip("\n"):
                empty += 1
                continue
            ranges = _occurrences(full, match) if match is not None else [{"type": "ALL"}]
            occurrences += len(ranges)
            where = {"objectId": object_id, **({"cellLocation": loc} if loc else {})}
            for rng in ranges:
                if text_style:
                    requests.append({"updateTextStyle": {**where, "textRange": rng, "style": text_style, "fields": ",".join(fields)}})
                if alignment is not None:
                    requests.append({"updateParagraphStyle": {
                        **where, "textRange": rng, "style": {"alignment": applied["alignment"]}, "fields": "alignment",
                    }})
        if match is not None and not occurrences:
            raise RuntimeError(f"no match for {match!r} in {object_id!r} (matching is case-sensitive)")
    if not requests:
        raise RuntimeError(f"{object_id!r} has no text to style: set its text first, or pass fill_color")

    plan: dict = {"slide_number": number, "object_id": object_id, "applies": applied}
    if cells is not None:
        plan["cells"] = cells
    if match is not None:
        plan["match"] = match
        plan["occurrences"] = occurrences
    if empty:
        plan["skipped_empty"] = empty
    if dry_run:
        return {"dry_run": True, "action": "format_slide_element", **plan}
    _batch(pid, requests, pres)
    return {"presentation_id": pid, "formatted": True, **plan}


# ---- images and charts ----------------------------------------------------------------------

def _placement(pres: dict, slide: str | None, replace: str | None, box: tuple, image_only: bool) -> tuple:
    """Resolve where a new image or chart goes: (slide number, slide id, element being replaced)."""
    if (slide is None) == (replace is None):
        raise RuntimeError("pass exactly one of `slide` (to add) or `replace` (an element id to swap out)")
    if slide is not None:
        index, picked = _pick_slide(pres.get("slides", []), slide)
        return index + 1, picked["objectId"], None
    if any(v is not None for v in box):
        raise RuntimeError("x, y, width and height apply only when adding: a replacement takes the old element's place")
    number, s, el, grouped = _locate(pres.get("slides", []), replace)
    if image_only and "image" not in el:
        raise RuntimeError(f"{replace!r} is a {_kind(el)}, not an image")
    if grouped:
        raise RuntimeError(f"{replace!r} is inside a group; ungroup it in Slides first")
    return number, s["objectId"], el


@api_errors
def insert_image(
    item: str,
    url: str,
    slide: str | None = None,
    replace: str | None = None,
    x: float | None = None,
    y: float | None = None,
    width: float | None = None,
    height: float | None = None,
    confirm: bool = False,
    dry_run: bool = False,
) -> dict:
    """Add an image to a slide, or replace an image, in a Google Slides presentation (item = URL or ID).

    `url` is a public http(s) address of a PNG, JPEG or GIF (under 50 MB and 25 megapixels, URL at
    most 2 KB). Slides fetches it once and stores a copy, so a link that needs a sign-in, such as
    a private Drive file, fails.

    Pass `slide` (a 1-based number or a slide id) to add the image. `x`/`y` place its top-left
    corner and `width`/`height` bound it, in points; the image keeps its aspect ratio inside that
    box. Leave them out to let Slides place and size it. Adding needs no confirmation.

    Or pass `replace` (an image's element id from read_presentation) to swap in the new picture,
    fitted inside the old one's frame. Replacing is destructive: without confirm=true it returns a
    preview and writes nothing. dry_run=true reports the plan without writing.
    """
    url = _image_url(url)
    pid, pres = _get(item)
    number, page_id, old = _placement(pres, slide, replace, (x, y, width, height), image_only=True)
    if old is None:
        props = _box_props(page_id, x, y, width, height)
        plan = {"slide_number": number, "slide_id": page_id, "url": _clip(url), **_box(x, y, width, height)}
        if dry_run:
            return {"dry_run": True, "action": "insert_image", **plan}
        oid = _new_id()
        _batch(pid, [{"createImage": {"objectId": oid, "url": url, "elementProperties": props}}], pres)
        return {"presentation_id": pid, "object_id": oid, **plan}
    plan = {"slide_number": number, "object_id": replace, "replaces": "image", "url": _clip(url)}
    if (early := _gate_or_dry_run("insert_image", plan, confirm, dry_run, destructive=True)) is not None:
        return early
    _batch(pid, [{"replaceImage": {"imageObjectId": replace, "url": url, "imageReplaceMethod": "CENTER_INSIDE"}}], pres)
    return {"presentation_id": pid, "replaced": True, **plan}


def _charts(sid: str) -> list[dict]:
    got = sheets().spreadsheets().get(
        spreadsheetId=sid, fields="sheets(properties(title),charts(chartId,spec(title)))"
    ).execute()
    return [
        {"chart_id": ch["chartId"], "title": ch.get("spec", {}).get("title", ""), "tab": sh.get("properties", {}).get("title")}
        for sh in got.get("sheets", [])
        for ch in sh.get("charts", [])
    ]


@api_errors
def insert_sheets_chart(
    item: str,
    spreadsheet: str,
    slide: str | None = None,
    replace: str | None = None,
    chart_id: int | None = None,
    linked: bool = True,
    x: float | None = None,
    y: float | None = None,
    width: float | None = None,
    height: float | None = None,
    confirm: bool = False,
    dry_run: bool = False,
) -> dict:
    """Add a Google Sheets chart to a slide, or put one in an element's place (item = URL or ID).

    `spreadsheet` is the URL or ID of the spreadsheet holding the chart. `chart_id` picks the
    chart; leave it out when the spreadsheet has exactly one, otherwise the error lists every
    chart's id, title and tab. linked=true (the default) keeps the chart linked to the sheet so it
    can be updated from Slides; false embeds a static picture of it.

    Pass `slide` (a 1-based number or a slide id) to add the chart, placed and bounded by
    `x`/`y`/`width`/`height` in points as in insert_image. Adding needs no confirmation.

    Or pass `replace` (an element id from read_presentation, such as an older chart, an image or
    a placeholder) to put the chart at that element's position and size and delete the element.
    Replacing is destructive: without confirm=true it returns a preview and writes nothing.
    dry_run=true reports the plan without writing.
    """
    sid = parse_ref(spreadsheet).id
    pid, pres = _get(item)
    number, page_id, old = _placement(pres, slide, replace, (x, y, width, height), image_only=False)
    if old is not None and "size" not in old:
        raise RuntimeError(f"{replace!r} is a {_kind(old)} with no size of its own for a chart to take")
    charts = _charts(sid)
    if chart_id is None:
        if len(charts) != 1:
            listed = "; ".join(f"{c['chart_id']} ({c['title'] or 'untitled'}, tab {c['tab']})" for c in charts)
            raise RuntimeError(
                f"pass chart_id: the spreadsheet has {len(charts)} charts" + (f": {listed}" if listed else "")
            )
        chart_id = charts[0]["chart_id"]
    elif not any(c["chart_id"] == chart_id for c in charts):
        listed = "; ".join(f"{c['chart_id']} ({c['title'] or 'untitled'}, tab {c['tab']})" for c in charts) or "none"
        raise RuntimeError(f"the spreadsheet has no chart {chart_id}; its charts: {listed}")
    chart = next(c for c in charts if c["chart_id"] == chart_id)

    if old is None:
        props = _box_props(page_id, x, y, width, height)
    else:
        props = {"pageObjectId": page_id, "size": old["size"]}
        if "transform" in old:
            props["transform"] = old["transform"]
    plan: dict = {
        "slide_number": number,
        "spreadsheet_id": sid,
        "chart_id": chart_id,
        "chart_title": chart["title"],
        "linked": linked,
    }
    if old is None:
        plan.update(slide_id=page_id, **_box(x, y, width, height))
    else:
        plan.update(replaces=replace, replaces_kind=_kind(old), deletes_text=_clip(_element_text(old)))
    if (early := _gate_or_dry_run("insert_sheets_chart", plan, confirm, dry_run, destructive=old is not None)) is not None:
        return early
    oid = _new_id()
    requests: list[dict] = [{"createSheetsChart": {
        "objectId": oid,
        "spreadsheetId": sid,
        "chartId": chart_id,
        "linkingMode": "LINKED" if linked else "NOT_LINKED_IMAGE",
        "elementProperties": props,
    }}]
    if old is not None:
        requests.append({"deleteObject": {"objectId": replace}})
    _batch(pid, requests, pres)
    return {"presentation_id": pid, "object_id": oid, **plan}


_TOOLS = (
    create_shape,
    move_resize_element,
    delete_element,
    edit_slide_table,
    format_slide_element,
    insert_image,
    insert_sheets_chart,
)
