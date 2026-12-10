//! Google Slides element tools: shapes, table structure, formatting, images and Sheets charts.
//!
//! `slides` owns reading, slide-level edits, text and comments; this module edits the elements on
//! a slide and shares its helpers. Elements are addressed by the `id`s `read_presentation` returns.
//! Geometry is in points (1 pt = 12,700 EMU) measured from the slide's top-left corner, the same
//! units `read_presentation(geometry=true)` reports.
//!
//! Slides cannot change a slide's layout, apply a theme or copy a slide in from another deck: its
//! API has no request for any of them (`layoutObjectId` and `masterObjectId` are read-only), so
//! there are no tools for them here.

use serde_json::{json, Map, Value};

use super::slides::{
    array, batch, clip, fields, geometry, get, pick_slide, pt, repr, slide_text, slides_of, str_of, text_of,
    walk, EMU_PER_PT,
};
use super::{merge, ToolDef, ToolOutput};
use crate::args::Args;
use crate::clients::GoogleApi;
use crate::error::{Result, ToolError};
use crate::guard::preview_response;
use crate::ids::parse_ref;
use crate::tools::docs::hex_to_rgb;

const CREATE_SHAPE_DOC: &str = r#"Add a text box or shape to a slide of a Google Slides presentation (item = URL or ID).

`slide` is a 1-based number (e.g. "3") or a slide id from read_presentation. `x`/`y` place the
shape's top-left corner and `width`/`height` size it, in points from the slide's top-left
(read_presentation's `page_size` is the slide's size; a 16:9 deck is 720 x 405).
`shape_type` is TEXT_BOX (the default) or another Slides shape type such as RECTANGLE,
ROUND_RECTANGLE, ELLIPSE, TRIANGLE, RIGHT_ARROW, STAR_5 or CLOUD. `text`, if given, is
written into the new shape; a "\n" starts a new paragraph. Returns the new element's
`object_id`, usable with set_shape_text, format_slide_element and the other element tools.

Nothing existing is changed, so this is not gated. dry_run=true reports the plan without
writing."#;

const MOVE_RESIZE_ELEMENT_DOC: &str = r#"Move and/or resize one element on a slide of a Google Slides presentation (item = URL or ID).

`object_id` is an element id from read_presentation: a shape, text box, image, chart, line,
table or group. `x`/`y` set its top-left corner and `width`/`height` its size, in points from
the slide's top-left; leave any out to keep its current value. read_presentation with
geometry=true shows where everything is now.

A rotated element can be moved but not resized. A table can be moved but not scaled: change
its column widths with edit_slide_table. An element inside a group moves with its group, so
move the group instead. Nothing is lost, so this is not gated; dry_run=true reports the before
and after without writing."#;

const DELETE_ELEMENT_DOC: &str = r#"Delete one element from a slide of a Google Slides presentation (item = URL or ID).

`object_id` is an element id from read_presentation: a shape, text box, placeholder, table,
image, chart, line or group (deleting a group deletes everything in it). To remove a whole
slide use delete_slide; to empty a shape but keep it use set_shape_text with "".

dry_run=true reports exactly what would be removed without writing. This tool is destructive:
without confirm=true it returns a preview of the element (its kind and text) and deletes
nothing."#;

const EDIT_SLIDE_TABLE_DOC: &str = r#"Change the structure of a table on a slide of a Google Slides presentation (item = URL or ID).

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
of the text affected and writes nothing. Other changes lose nothing and need no confirmation."#;

const FORMAT_SLIDE_ELEMENT_DOC: &str = r#"Format the text and fill of a shape, text box or table on a slide (item = URL or ID).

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
without writing."#;

const INSERT_IMAGE_DOC: &str = r#"Add an image to a slide, or replace an image, in a Google Slides presentation (item = URL or ID).

`url` is a public http(s) address of a PNG, JPEG or GIF (under 50 MB and 25 megapixels, URL at
most 2 KB). Slides fetches it once and stores a copy, so a link that needs a sign-in, such as
a private Drive file, fails.

Pass `slide` (a 1-based number or a slide id) to add the image. `x`/`y` place its top-left
corner and `width`/`height` bound it, in points; the image keeps its aspect ratio inside that
box. Leave them out to let Slides place and size it. Adding needs no confirmation.

Or pass `replace` (an image's element id from read_presentation) to swap in the new picture,
fitted inside the old one's frame. Replacing is destructive: without confirm=true it returns a
preview and writes nothing. dry_run=true reports the plan without writing."#;

const INSERT_SHEETS_CHART_DOC: &str = r#"Add a Google Sheets chart to a slide, or put one in an element's place (item = URL or ID).

`spreadsheet` is the URL or ID of the spreadsheet holding the chart. `chart_id` picks the
chart; leave it out when the spreadsheet has exactly one, otherwise the error lists every
chart's id, title and tab. linked=true (the default) keeps the chart linked to the sheet so it
can be updated from Slides; false embeds a static picture of it.

Pass `slide` (a 1-based number or a slide id) to add the chart, placed and bounded by
`x`/`y`/`width`/`height` in points as in insert_image. Adding needs no confirmation.

Or pass `replace` (an element id from read_presentation, such as an older chart, an image or
a placeholder) to put the chart at that element's position and size and delete the element.
Replacing is destructive: without confirm=true it returns a preview and writes nothing.
dry_run=true reports the plan without writing."#;

const KINDS: &[(&str, &str)] = &[
    ("shape", "shape"),
    ("table", "table"),
    ("image", "image"),
    ("sheetsChart", "chart"),
    ("line", "line"),
    ("video", "video"),
    ("wordArt", "word art"),
    ("elementGroup", "group"),
];
const ALIGNMENTS: &[&str] = &["START", "CENTER", "END", "JUSTIFIED"];
const TABLE_ACTIONS: &[&str] = &[
    "insert_rows",
    "insert_columns",
    "delete_rows",
    "delete_columns",
    "merge_cells",
    "unmerge_cells",
    "set_column_width",
];
/// insertTableRows/insertTableColumns' documented per-request limit.
const MAX_TABLE_INSERT: i64 = 20;
/// Points; Slides rejects narrower columns (406,400 EMU).
const MIN_COLUMN_WIDTH: f64 = 32.0;
/// createImage/replaceImage's documented URL limit.
const MAX_URL_BYTES: usize = 2048;

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(ToolError::msg(m))
}

fn id_of(v: &Value) -> &str {
    str_of(v.get("objectId"))
}

/// A client-chosen object id, so a created element can be written to in the same batch.
fn new_id() -> String {
    format!("gmcp_{}", uuid::Uuid::new_v4().simple())
}

struct Located<'a> {
    number: usize,
    slide: &'a Value,
    el: &'a Value,
    grouped: bool,
}

fn locate<'a>(slide_list: &'a [Value], object_id: &str) -> Result<Located<'a>> {
    for (i, slide) in slide_list.iter().enumerate() {
        for el in array(slide.get("pageElements")) {
            if id_of(el) == object_id {
                return Ok(Located { number: i + 1, slide, el, grouped: false });
            }
            for child in walk(array(el.get("elementGroup").and_then(|g| g.get("children")))) {
                if id_of(child) == object_id {
                    return Ok(Located { number: i + 1, slide, el: child, grouped: true });
                }
            }
        }
    }
    if slide_list.iter().any(|s| id_of(s) == object_id) {
        return err(format!(
            "{} is a slide, not an element on one (use the slide tools for slides)",
            repr(object_id)
        ));
    }
    err(format!("no page element with id {} on any slide (ids come from read_presentation)", repr(object_id)))
}

fn kind(el: &Value) -> &'static str {
    KINDS.iter().find(|(key, _)| el.get(*key).is_some()).map_or("element", |(_, label)| label)
}

fn element_text(el: &Value) -> String {
    slide_text(&json!({ "pageElements": [el] }))
}

fn dimension(v: f64) -> Value {
    json!({"magnitude": v, "unit": "PT"})
}

/// elementProperties for a new element; position and size are each optional, as a pair.
fn box_props(
    page_id: &str,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<Value> {
    if x.is_some() != y.is_some() {
        return err("pass x and y together");
    }
    if width.is_some() != height.is_some() {
        return err("pass width and height together");
    }
    let mut props = json!({"pageObjectId": page_id});
    if let (Some(w), Some(h)) = (width, height) {
        if w <= 0.0 || h <= 0.0 {
            return err("width and height must be greater than 0 points");
        }
        props["size"] = json!({"width": dimension(w), "height": dimension(h)});
    }
    if let (Some(x), Some(y)) = (x, y) {
        props["transform"] =
            json!({"scaleX": 1, "scaleY": 1, "translateX": x, "translateY": y, "unit": "PT"});
    }
    Ok(props)
}

fn box_of(x: Option<f64>, y: Option<f64>, width: Option<f64>, height: Option<f64>) -> Map<String, Value> {
    [("x", x), ("y", y), ("width", width), ("height", height)]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k.to_string(), json!(v))))
        .collect()
}

fn image_url(url: &str) -> Result<String> {
    let url = url.trim();
    let scheme = url::Url::parse(url).map(|u| u.scheme().to_string()).unwrap_or_default();
    if scheme != "http" && scheme != "https" {
        let head: String = url.chars().take(80).collect();
        return err(format!("url must be a public http(s) address, got {}", repr(&head)));
    }
    if url.len() > MAX_URL_BYTES {
        return err(format!("url is longer than Slides' {MAX_URL_BYTES}-byte limit"));
    }
    Ok(url.to_string())
}

fn with(mut base: Value, extra: &Value) -> Value {
    merge(&mut base, fields(extra));
    base
}

fn gate_or_dry_run(
    action: &str,
    impact: &Value,
    confirm: bool,
    dry_run: bool,
    destructive: bool,
) -> Option<ToolOutput> {
    if dry_run {
        return Some(with(json!({"dry_run": true, "action": action}), impact).into());
    }
    if destructive && !confirm {
        return Some(preview_response(action, impact.clone()).into());
    }
    None
}

// ---- shapes ---------------------------------------------------------------------------------

async fn create_shape(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let slide = args.req_str("slide")?;
    let (x, y) = (args.req_f64("x")?, args.req_f64("y")?);
    let (width, height) = (args.req_f64("width")?, args.req_f64("height")?);
    let shape_type = args.str_or("shape_type", "TEXT_BOX")?;
    let text = args.opt_str("text")?;
    let dry_run = args.bool_or("dry_run", false)?;

    let kind = shape_type.trim().to_uppercase();
    let well_formed = kind.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && kind.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !well_formed || kind == "TYPE_UNSPECIFIED" {
        return err(format!(
            "shape_type must be a Slides shape type such as TEXT_BOX or RECTANGLE, got {}",
            repr(&shape_type)
        ));
    }
    let (pid, pres) = get(api, &item, false).await?;
    let (index, picked) = pick_slide(slides_of(&pres), &slide)?;
    let page_id = id_of(picked);
    let props = box_props(page_id, Some(x), Some(y), Some(width), Some(height))?;
    let mut plan = json!({"slide_number": index + 1, "slide_id": page_id, "shape_type": kind});
    merge(&mut plan, box_of(Some(x), Some(y), Some(width), Some(height)));
    plan["text"] = text.as_deref().filter(|t| !t.is_empty()).map(clip).map_or(Value::Null, Value::from);
    if dry_run {
        return Ok(with(json!({"dry_run": true, "action": "create_shape"}), &plan).into());
    }
    let oid = new_id();
    let mut requests =
        vec![json!({"createShape": {"objectId": oid, "shapeType": kind, "elementProperties": props}})];
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        requests.push(json!({"insertText": {"objectId": oid, "insertionIndex": 0, "text": text}}));
    }
    batch(api, &pid, requests, Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "object_id": oid}), &plan).into())
}

async fn move_resize_element(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let object_id = args.req_str("object_id")?;
    let (x, y) = (args.opt_f64("x")?, args.opt_f64("y")?);
    let (width, height) = (args.opt_f64("width")?, args.opt_f64("height")?);
    let dry_run = args.bool_or("dry_run", false)?;

    if [x, y, width, height].iter().all(Option::is_none) {
        return err("nothing to change: pass at least one of x, y, width, height");
    }
    for (name, v) in [("width", width), ("height", height)] {
        if v.is_some_and(|v| v <= 0.0) {
            return err(format!("{name} must be greater than 0 points"));
        }
    }
    let (pid, pres) = get(api, &item, false).await?;
    let found = locate(slides_of(&pres), &object_id)?;
    let el = found.el;
    if found.grouped {
        return err(format!(
            "{} is inside a group, so it moves with the group: move the group instead",
            repr(&object_id)
        ));
    }
    let before = geometry(el);
    if width.is_some() || height.is_some() {
        if el.get("table").is_some() {
            return err(format!(
                "{} is a table: move it here, but set its column widths with edit_slide_table",
                repr(&object_id)
            ));
        }
        if before.rotated {
            return err(format!("{} is rotated, so it can be moved but not resized here", repr(&object_id)));
        }
        if before.size.is_none() {
            return err(format!(
                "{} has no size of its own to scale (it is a {})",
                repr(&object_id),
                kind(el)
            ));
        }
    }

    let t = el.get("transform").filter(|t| t.as_object().is_some_and(|o| !o.is_empty()));
    let field = |k: &str, default: f64| match t {
        Some(t) => t.get(k).and_then(Value::as_f64).unwrap_or(0.0),
        None => default,
    };
    let to_pt = if t.and_then(|t| t.get("unit")).and_then(Value::as_str) == Some("PT") {
        1.0
    } else {
        1.0 / EMU_PER_PT
    };
    let mut transform = json!({
        "scaleX": field("scaleX", 1.0),
        "scaleY": field("scaleY", 1.0),
        "shearX": field("shearX", 0.0),
        "shearY": field("shearY", 0.0),
        "translateX": x.unwrap_or_else(|| field("translateX", 0.0) * to_pt),
        "translateY": y.unwrap_or_else(|| field("translateY", 0.0) * to_pt),
        "unit": "PT",
    });
    // The visual size is the intrinsic size times the scale, so resizing rescales.
    for (axis, wanted, dim) in [("X", width, "width"), ("Y", height, "height")] {
        let Some(wanted) = wanted else { continue };
        let intrinsic = pt(el.get("size").and_then(|s| s.get(dim)));
        if intrinsic == 0.0 {
            return err(format!(
                "{} has no {dim} to scale (a straight line, for instance)",
                repr(&object_id)
            ));
        }
        transform[format!("scale{axis}")] = json!(wanted / intrinsic);
    }

    let (bw, bh) = before.size.map_or((Value::Null, Value::Null), |(w, h)| (json!(w), json!(h)));
    let plan = json!({
        "slide_number": found.number,
        "object_id": object_id,
        "before": {"x": before.x, "y": before.y, "width": bw, "height": bh},
        "after": {
            "x": transform["translateX"],
            "y": transform["translateY"],
            "width": width.map_or(bw, Value::from),
            "height": height.map_or(bh, Value::from),
        },
    });
    if dry_run {
        return Ok(with(json!({"dry_run": true, "action": "move_resize_element"}), &plan).into());
    }
    let request = json!({"updatePageElementTransform": {
        "objectId": object_id, "applyMode": "ABSOLUTE", "transform": transform,
    }});
    batch(api, &pid, vec![request], Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "updated": true}), &plan).into())
}

async fn delete_element(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let object_id = args.req_str("object_id")?;
    let confirm = args.bool_or("confirm", false)?;
    let dry_run = args.bool_or("dry_run", false)?;

    let (pid, pres) = get(api, &item, false).await?;
    let found = locate(slides_of(&pres), &object_id)?;
    let impact = json!({
        "slide_number": found.number,
        "object_id": object_id,
        "kind": kind(found.el),
        "elements": walk(std::slice::from_ref(found.el)).len(),
        "deletes_text": clip(&element_text(found.el)),
    });
    if let Some(early) = gate_or_dry_run("delete_element", &impact, confirm, dry_run, true) {
        return Ok(early);
    }
    batch(api, &pid, vec![json!({"deleteObject": {"objectId": object_id}})], Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "deleted": true}), &impact).into())
}

// ---- tables ---------------------------------------------------------------------------------

/// (row, column, row_span, column_span) of every merged cell in a table.
fn merges(table: &Value) -> Vec<(i64, i64, i64, i64)> {
    let mut out = Vec::new();
    for (r, row) in array(table.get("tableRows")).iter().enumerate() {
        for (c, cell) in array(row.get("tableCells")).iter().enumerate() {
            let rs = cell.get("rowSpan").and_then(Value::as_i64).unwrap_or(1);
            let cs = cell.get("columnSpan").and_then(Value::as_i64).unwrap_or(1);
            if rs > 1 || cs > 1 {
                out.push((r as i64, c as i64, rs, cs));
            }
        }
    }
    out
}

fn cell_texts(table: &Value, rows: std::ops::Range<i64>, cols: std::ops::Range<i64>) -> Vec<String> {
    let grid = array(table.get("tableRows"));
    let mut texts = Vec::new();
    for r in rows {
        let cells = grid.get(r as usize).map_or(&[][..], |row| array(row.get("tableCells")));
        for c in cols.clone() {
            if let Some(cell) = cells.get(c as usize) {
                let t = text_of(cell.get("text"));
                if !t.is_empty() {
                    texts.push(t);
                }
            }
        }
    }
    texts
}

fn table_dims(table: &Value) -> (i64, i64) {
    let n_rows =
        table.get("rows").and_then(Value::as_i64).unwrap_or(array(table.get("tableRows")).len() as i64);
    (n_rows, table.get("columns").and_then(Value::as_i64).unwrap_or(0))
}

async fn edit_slide_table(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let object_id = args.req_str("object_id")?;
    let action = args.req_str("action")?.trim().to_lowercase();
    let row = args.opt_i64("row")?;
    let column = args.opt_i64("column")?;
    let count = args.i64_or("count", 1)?;
    let row_span = args.opt_i64("row_span")?;
    let column_span = args.opt_i64("column_span")?;
    let width = args.opt_f64("width")?;
    let confirm = args.bool_or("confirm", false)?;
    let dry_run = args.bool_or("dry_run", false)?;

    if !TABLE_ACTIONS.contains(&action.as_str()) {
        return err(format!("unknown action {}: use one of {}", repr(&action), TABLE_ACTIONS.join(", ")));
    }
    let given = [
        ("row", row.is_some()),
        ("column", column.is_some()),
        ("row_span", row_span.is_some()),
        ("column_span", column_span.is_some()),
        ("width", width.is_some()),
    ];
    let allowed: &[&str] = match action.as_str() {
        "insert_rows" | "delete_rows" => &["row"],
        "insert_columns" | "delete_columns" => &["column"],
        "merge_cells" | "unmerge_cells" => &["row", "column", "row_span", "column_span"],
        _ => &["column", "width"],
    };
    let mut stray: Vec<&str> =
        given.iter().filter(|(name, set)| *set && !allowed.contains(name)).map(|(name, _)| *name).collect();
    if !stray.is_empty() {
        stray.sort_unstable();
        return err(format!("{action} does not take {}", stray.join(", ")));
    }

    let (pid, pres) = get(api, &item, false).await?;
    let found = locate(slides_of(&pres), &object_id)?;
    let Some(table) = found.el.get("table") else {
        return err(format!("{} is a {}, not a table", repr(&object_id), kind(found.el)));
    };
    let (n_rows, n_cols) = table_dims(table);
    let base = json!({
        "slide_number": found.number,
        "object_id": object_id,
        "action": action,
        "table_size": format!("{n_rows}x{n_cols}"),
    });
    let mut requests: Vec<Value> = Vec::new();
    let mut destructive = false;
    let plan;

    if matches!(action.as_str(), "insert_rows" | "insert_columns" | "delete_rows" | "delete_columns") {
        let rows_axis = action.ends_with("rows");
        let (at, limit, name) = if rows_axis { (row, n_rows, "row") } else { (column, n_cols, "column") };
        let Some(at) = at else {
            return err(format!("{action} needs `{name}`"));
        };
        let location = |i: i64| {
            if rows_axis {
                json!({"rowIndex": i, "columnIndex": 0})
            } else {
                json!({"rowIndex": 0, "columnIndex": i})
            }
        };
        if action.starts_with("insert") {
            if !(1..=MAX_TABLE_INSERT).contains(&count) {
                return err(format!("count must be between 1 and {MAX_TABLE_INSERT}"));
            }
            if !(0..=limit).contains(&at) {
                return err(format!(
                    "{name} {at} is out of range: this table has {limit} {name}s, so use 0-{limit}"
                ));
            }
            // Insert above the cell now at `at`, or below the last one to append.
            let (reference, below) = if at < limit { (at, false) } else { (limit - 1, true) };
            let key = if rows_axis { "insertTableRows" } else { "insertTableColumns" };
            requests.push(json!({ key: {
                "tableObjectId": object_id, "cellLocation": location(reference), "insertBelow": below, "number": count,
            }}));
            plan = with(base, &json!({ name: at, "count": count }));
        } else {
            if count < 1 || at < 0 || at + count > limit {
                return err(format!(
                    "{name}s {at}-{} are out of range: this table has {limit} {name}s",
                    at + count - 1
                ));
            }
            if count == limit {
                return err(format!(
                    "that would delete every {name}, and with it the table: use delete_element"
                ));
            }
            let band = at..at + count;
            for (r, c, rs, cs) in merges(table) {
                let (start, span) = if rows_axis { (r, rs) } else { (c, cs) };
                if start < band.end && start + span > band.start {
                    return err(format!(
                        "a merged cell at row {r}, column {c} crosses those {name}s: unmerge it first"
                    ));
                }
            }
            let texts = if rows_axis {
                cell_texts(table, band.clone(), 0..n_cols)
            } else {
                cell_texts(table, 0..n_rows, band.clone())
            };
            destructive = !texts.is_empty();
            let key = if rows_axis { "deleteTableRow" } else { "deleteTableColumn" };
            // Each delete shifts the rest up (or left), so the same index is deleted `count` times.
            for _ in band {
                requests.push(json!({ key: {"tableObjectId": object_id, "cellLocation": location(at)} }));
            }
            plan = with(base, &json!({ name: at, "count": count, "deletes_text": clip(&texts.join("\n")) }));
        }
    } else if action == "merge_cells" || action == "unmerge_cells" {
        let (Some(row), Some(column)) = (row, column) else {
            return err(format!("{action} needs `row` and `column`"));
        };
        let head = merges(table)
            .into_iter()
            .find(|(r, c, _, _)| (*r, *c) == (row, column))
            .map(|(_, _, rs, cs)| (rs, cs));
        let (mut row_span, mut column_span) = (row_span, column_span);
        if action == "unmerge_cells" && row_span.is_none() && column_span.is_none() {
            let Some((rs, cs)) = head else {
                return err(format!("the cell at row {row}, column {column} is not merged"));
            };
            (row_span, column_span) = (Some(rs), Some(cs));
        }
        let (row_span, column_span) = (row_span.unwrap_or(1), column_span.unwrap_or(1));
        if row_span < 1 || column_span < 1 {
            return err("row_span and column_span must be at least 1");
        }
        if row < 0 || column < 0 || row + row_span > n_rows || column + column_span > n_cols {
            return err(format!("that block runs outside the {n_rows}x{n_cols} table"));
        }
        let span = json!({
            "location": {"rowIndex": row, "columnIndex": column}, "rowSpan": row_span, "columnSpan": column_span,
        });
        let mut p = with(
            base,
            &json!({"row": row, "column": column, "row_span": row_span, "column_span": column_span}),
        );
        if action == "merge_cells" {
            if row_span * column_span < 2 {
                return err("a merge needs at least two cells: set row_span and/or column_span above 1");
            }
            let joined = cell_texts(table, row..row + row_span, column..column + column_span);
            destructive = joined.len() > 1;
            p["joins_text"] = json!(clip(&joined.join("\n")));
            requests.push(json!({"mergeTableCells": {"objectId": object_id, "tableRange": span}}));
        } else {
            requests.push(json!({"unmergeTableCells": {"objectId": object_id, "tableRange": span}}));
        }
        plan = p;
    } else {
        // set_column_width
        let Some(width) = width else {
            return err("set_column_width needs `width` in points");
        };
        if width < MIN_COLUMN_WIDTH {
            return err(format!(
                "width must be at least {} points (Slides' minimum)",
                MIN_COLUMN_WIDTH as i64
            ));
        }
        if let Some(c) = column.filter(|c| !(0..n_cols).contains(c)) {
            return err(format!("column {c} is out of range: this table has {n_cols} columns"));
        }
        let mut update = json!({
            "objectId": object_id,
            "tableColumnProperties": {"columnWidth": dimension(width)},
            "fields": "columnWidth",
        });
        if let Some(c) = column {
            update["columnIndices"] = json!([c]);
        }
        requests.push(json!({ "updateTableColumnProperties": update }));
        let widths: Vec<f64> =
            array(table.get("tableColumns")).iter().map(|c| pt(c.get("columnWidth"))).collect();
        let before = match column {
            Some(c) if (c as usize) < widths.len() => json!(widths[c as usize]),
            _ => json!(widths),
        };
        plan = with(base, &json!({"column": column, "width": width, "before": before}));
    }

    if let Some(early) = gate_or_dry_run("edit_slide_table", &plan, confirm, dry_run, destructive) {
        return Ok(early);
    }
    batch(api, &pid, requests, Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "updated": true}), &plan).into())
}

// ---- formatting -----------------------------------------------------------------------------

/// Everything that occupies a text index (runs and auto text), with the final newline.
fn full_text(text: Option<&Value>) -> String {
    array(text.and_then(|t| t.get("textElements")))
        .iter()
        .filter_map(|te| te.get("textRun").or_else(|| te.get("autoText")))
        .map(|run| str_of(run.get("content")))
        .collect()
}

/// Length in UTF-16 code units, the unit Slides text indexes count in.
fn u16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn occurrences(text: &str, pattern: &str) -> Vec<Value> {
    text.match_indices(pattern)
        .map(|(i, _)| {
            let lo = u16_len(&text[..i]);
            json!({"type": "FIXED_RANGE", "startIndex": lo, "endIndex": lo + u16_len(pattern)})
        })
        .collect()
}

async fn format_slide_element(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let object_id = args.req_str("object_id")?;
    let row = args.opt_i64("row")?;
    let column = args.opt_i64("column")?;
    let pattern = args.opt_str("match")?;
    let flags = [
        ("bold", args.opt_bool("bold")?),
        ("italic", args.opt_bool("italic")?),
        ("underline", args.opt_bool("underline")?),
    ];
    let font_family = args.opt_str("font_family")?;
    let font_size = args.opt_f64("font_size")?;
    let color = args.opt_str("color")?;
    let alignment = args.opt_str("alignment")?;
    let fill_color = args.opt_str("fill_color")?;
    let dry_run = args.bool_or("dry_run", false)?;

    let mut text_style = Map::new();
    let mut mask: Vec<&str> = Vec::new();
    let mut applied = Map::new();
    for (name, value) in flags {
        if let Some(v) = value {
            text_style.insert(name.into(), json!(v));
            mask.push(name);
            applied.insert(name.into(), json!(v));
        }
    }
    if let Some(family) = &font_family {
        if family.trim().is_empty() {
            return err("font_family must be a font name such as 'Roboto'");
        }
        text_style.insert("fontFamily".into(), json!(family.trim()));
        mask.push("fontFamily");
        applied.insert("font_family".into(), json!(family.trim()));
    }
    if let Some(size) = font_size {
        if size <= 0.0 {
            return err("font_size must be greater than 0 points");
        }
        text_style.insert("fontSize".into(), dimension(size));
        mask.push("fontSize");
        applied.insert("font_size".into(), json!(size));
    }
    if let Some(color) = &color {
        text_style.insert("foregroundColor".into(), json!({"opaqueColor": {"rgbColor": hex_to_rgb(color)?}}));
        mask.push("foregroundColor");
        applied.insert("color".into(), json!(color.trim()));
    }
    let alignment = match alignment {
        Some(a) if !ALIGNMENTS.contains(&a.trim().to_uppercase().as_str()) => {
            return err(format!("alignment must be one of {}, got {}", ALIGNMENTS.join(", "), repr(&a)));
        }
        Some(a) => {
            let a = a.trim().to_uppercase();
            applied.insert("alignment".into(), json!(a));
            Some(a)
        }
        None => None,
    };
    let fill = match &fill_color {
        Some(f) => {
            let fill = json!({"solidFill": {"color": {"rgbColor": hex_to_rgb(f)?}}});
            applied.insert("fill_color".into(), json!(f.trim()));
            Some(fill)
        }
        None => None,
    };
    if applied.is_empty() {
        return err(
            "nothing to format: pass at least one of bold, italic, underline, font_family, font_size, color, alignment, fill_color",
        );
    }
    if let Some(p) = &pattern {
        if p.is_empty() {
            return err("match must be a non-empty string");
        }
        if p.contains('\n') {
            return err("match cannot span paragraphs; format one paragraph's text at a time");
        }
        if text_style.is_empty() && alignment.is_none() {
            return err(
                "match selects text, so pass a text option (fill_color always covers the whole shape)",
            );
        }
    }

    let (pid, pres) = get(api, &item, false).await?;
    let found = locate(slides_of(&pres), &object_id)?;
    let el = found.el;
    // (cellLocation or None, full text) for each target holding text.
    let mut targets: Vec<(Option<Value>, String)> = Vec::new();
    let mut requests: Vec<Value> = Vec::new();
    let mut cells = None;
    if let Some(table) = el.get("table") {
        let (n_rows, n_cols) = table_dims(table);
        if let Some(r) = row.filter(|r| !(0..n_rows).contains(r)) {
            return err(format!("row {r} is out of range: this table has {n_rows} rows"));
        }
        if let Some(c) = column.filter(|c| !(0..n_cols).contains(c)) {
            return err(format!("column {c} is out of range: this table has {n_cols} columns"));
        }
        let rows: Vec<i64> = row.map_or_else(|| (0..n_rows).collect(), |r| vec![r]);
        let cols: Vec<i64> = column.map_or_else(|| (0..n_cols).collect(), |c| vec![c]);
        let grid = array(table.get("tableRows"));
        for r in &rows {
            for c in &cols {
                let cell = grid
                    .get(*r as usize)
                    .and_then(|row| array(row.get("tableCells")).get(*c as usize))
                    .and_then(|cell| cell.get("text"));
                targets.push((Some(json!({"rowIndex": r, "columnIndex": c})), full_text(cell)));
            }
        }
        cells = Some(targets.len());
        if let Some(fill) = &fill {
            let mut update = json!({
                "objectId": object_id,
                "tableCellProperties": {"tableCellBackgroundFill": fill},
                "fields": "tableCellBackgroundFill.solidFill.color",
            });
            if row.is_some() || column.is_some() {
                update["tableRange"] = json!({
                    "location": {"rowIndex": row.unwrap_or(0), "columnIndex": column.unwrap_or(0)},
                    "rowSpan": if row.is_some() { 1 } else { n_rows },
                    "columnSpan": if column.is_some() { 1 } else { n_cols },
                });
            }
            requests.push(json!({ "updateTableCellProperties": update }));
        }
    } else if let Some(shape) = el.get("shape") {
        if row.is_some() || column.is_some() {
            return err(format!("{} is not a table, so row and column do not apply", repr(&object_id)));
        }
        targets.push((None, full_text(shape.get("text"))));
        if let Some(fill) = &fill {
            requests.push(json!({"updateShapeProperties": {
                "objectId": object_id,
                "shapeProperties": {"shapeBackgroundFill": fill},
                "fields": "shapeBackgroundFill.solidFill.color",
            }}));
        }
    } else {
        return err(format!(
            "{} is a {}: only shapes, text boxes and tables can be formatted",
            repr(&object_id),
            kind(el)
        ));
    }

    let mut found_ranges = 0;
    let mut empty = 0;
    if !text_style.is_empty() || alignment.is_some() {
        for (location, full) in &targets {
            if full.trim_end_matches('\n').is_empty() {
                empty += 1;
                continue;
            }
            let ranges = match &pattern {
                Some(p) => occurrences(full, p),
                None => vec![json!({"type": "ALL"})],
            };
            found_ranges += ranges.len();
            let mut target = json!({"objectId": object_id});
            if let Some(location) = location {
                target["cellLocation"] = location.clone();
            }
            for range in ranges {
                if !text_style.is_empty() {
                    let style = json!({"textRange": range, "style": text_style, "fields": mask.join(",")});
                    requests.push(json!({ "updateTextStyle": with(target.clone(), &style) }));
                }
                if let Some(a) = &alignment {
                    let style = json!({"textRange": range, "style": {"alignment": a}, "fields": "alignment"});
                    requests.push(json!({ "updateParagraphStyle": with(target.clone(), &style) }));
                }
            }
        }
        if let Some(p) = pattern.as_ref().filter(|_| found_ranges == 0) {
            return err(format!(
                "no match for {} in {} (matching is case-sensitive)",
                repr(p),
                repr(&object_id)
            ));
        }
    }
    if requests.is_empty() {
        return err(format!(
            "{} has no text to style: set its text first, or pass fill_color",
            repr(&object_id)
        ));
    }

    let mut plan = json!({"slide_number": found.number, "object_id": object_id, "applies": applied});
    if let Some(cells) = cells {
        plan["cells"] = json!(cells);
    }
    if let Some(p) = &pattern {
        plan["match"] = json!(p);
        plan["occurrences"] = json!(found_ranges);
    }
    if empty > 0 {
        plan["skipped_empty"] = json!(empty);
    }
    if dry_run {
        return Ok(with(json!({"dry_run": true, "action": "format_slide_element"}), &plan).into());
    }
    batch(api, &pid, requests, Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "formatted": true}), &plan).into())
}

// ---- images and charts ----------------------------------------------------------------------

/// Where a new image or chart goes: (slide number, slide id, element being replaced).
fn placement<'a>(
    pres: &'a Value,
    slide: Option<&str>,
    replace: Option<&str>,
    has_box: bool,
    image_only: bool,
) -> Result<(usize, String, Option<&'a Value>)> {
    match (slide, replace) {
        (Some(slide), None) => {
            let (index, picked) = pick_slide(slides_of(pres), slide)?;
            Ok((index + 1, id_of(picked).to_string(), None))
        }
        (None, Some(replace)) => {
            if has_box {
                return err(
                    "x, y, width and height apply only when adding: a replacement takes the old element's place",
                );
            }
            let found = locate(slides_of(pres), replace)?;
            if image_only && found.el.get("image").is_none() {
                return err(format!("{} is a {}, not an image", repr(replace), kind(found.el)));
            }
            if found.grouped {
                return err(format!("{} is inside a group; ungroup it in Slides first", repr(replace)));
            }
            Ok((found.number, id_of(found.slide).to_string(), Some(found.el)))
        }
        _ => err("pass exactly one of `slide` (to add) or `replace` (an element id to swap out)"),
    }
}

async fn insert_image(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let url = args.req_str("url")?;
    let slide = args.opt_str("slide")?;
    let replace = args.opt_str("replace")?;
    let (x, y) = (args.opt_f64("x")?, args.opt_f64("y")?);
    let (width, height) = (args.opt_f64("width")?, args.opt_f64("height")?);
    let confirm = args.bool_or("confirm", false)?;
    let dry_run = args.bool_or("dry_run", false)?;

    let url = image_url(&url)?;
    let (pid, pres) = get(api, &item, false).await?;
    let has_box = [x, y, width, height].iter().any(Option::is_some);
    let (number, page_id, old) = placement(&pres, slide.as_deref(), replace.as_deref(), has_box, true)?;
    if old.is_none() {
        let props = box_props(&page_id, x, y, width, height)?;
        let mut plan = json!({"slide_number": number, "slide_id": page_id, "url": clip(&url)});
        merge(&mut plan, box_of(x, y, width, height));
        if dry_run {
            return Ok(with(json!({"dry_run": true, "action": "insert_image"}), &plan).into());
        }
        let oid = new_id();
        let request = json!({"createImage": {"objectId": oid, "url": url, "elementProperties": props}});
        batch(api, &pid, vec![request], Some(&pres)).await?;
        return Ok(with(json!({"presentation_id": pid, "object_id": oid}), &plan).into());
    }
    let replace = replace.unwrap_or_default();
    let plan = json!({"slide_number": number, "object_id": replace, "replaces": "image", "url": clip(&url)});
    if let Some(early) = gate_or_dry_run("insert_image", &plan, confirm, dry_run, true) {
        return Ok(early);
    }
    let request = json!({"replaceImage": {
        "imageObjectId": replace, "url": url, "imageReplaceMethod": "CENTER_INSIDE",
    }});
    batch(api, &pid, vec![request], Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "replaced": true}), &plan).into())
}

struct Chart {
    id: i64,
    title: String,
    tab: String,
}

async fn charts(api: &dyn GoogleApi, sid: &str) -> Result<Vec<Chart>> {
    let got = api.sheets_get(sid, "sheets(properties(title),charts(chartId,spec(title)))").await?;
    let mut out = Vec::new();
    for sheet in array(got.get("sheets")) {
        // Python printed a missing tab title as None.
        let tab =
            sheet.get("properties").and_then(|p| p.get("title")).and_then(Value::as_str).unwrap_or("None");
        for chart in array(sheet.get("charts")) {
            out.push(Chart {
                id: chart.get("chartId").and_then(Value::as_i64).unwrap_or(0),
                title: str_of(chart.get("spec").and_then(|s| s.get("title"))).to_string(),
                tab: tab.to_string(),
            });
        }
    }
    Ok(out)
}

fn list_charts(charts: &[Chart]) -> String {
    charts
        .iter()
        .map(|c| {
            let title = if c.title.is_empty() { "untitled" } else { &c.title };
            format!("{} ({title}, tab {})", c.id, c.tab)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

async fn insert_sheets_chart(api: &dyn GoogleApi, args: &Args) -> Result<ToolOutput> {
    let item = args.req_str("item")?;
    let spreadsheet = args.req_str("spreadsheet")?;
    let slide = args.opt_str("slide")?;
    let replace = args.opt_str("replace")?;
    let chart_id = args.opt_i64("chart_id")?;
    let linked = args.bool_or("linked", true)?;
    let (x, y) = (args.opt_f64("x")?, args.opt_f64("y")?);
    let (width, height) = (args.opt_f64("width")?, args.opt_f64("height")?);
    let confirm = args.bool_or("confirm", false)?;
    let dry_run = args.bool_or("dry_run", false)?;

    let sid = parse_ref(&spreadsheet)?.id;
    let (pid, pres) = get(api, &item, false).await?;
    let has_box = [x, y, width, height].iter().any(Option::is_some);
    let (number, page_id, old) = placement(&pres, slide.as_deref(), replace.as_deref(), has_box, false)?;
    let replace = replace.unwrap_or_default();
    if let Some(old) = old.filter(|o| o.get("size").is_none()) {
        return err(format!(
            "{} is a {} with no size of its own for a chart to take",
            repr(&replace),
            kind(old)
        ));
    }
    let charts = charts(api, &sid).await?;
    let chart = match chart_id {
        None if charts.len() == 1 => &charts[0],
        None => {
            let listed = list_charts(&charts);
            let tail = if listed.is_empty() { String::new() } else { format!(": {listed}") };
            return err(format!("pass chart_id: the spreadsheet has {} charts{tail}", charts.len()));
        }
        Some(id) => match charts.iter().find(|c| c.id == id) {
            Some(c) => c,
            None => {
                let listed = list_charts(&charts);
                let listed = if listed.is_empty() { "none".to_string() } else { listed };
                return err(format!("the spreadsheet has no chart {id}; its charts: {listed}"));
            }
        },
    };

    let props = match old {
        None => box_props(&page_id, x, y, width, height)?,
        Some(old) => {
            let mut props = json!({"pageObjectId": page_id, "size": old["size"]});
            if let Some(t) = old.get("transform") {
                props["transform"] = t.clone();
            }
            props
        }
    };
    let mut plan = json!({
        "slide_number": number,
        "spreadsheet_id": sid,
        "chart_id": chart.id,
        "chart_title": chart.title,
        "linked": linked,
    });
    match old {
        None => {
            plan["slide_id"] = json!(page_id);
            merge(&mut plan, box_of(x, y, width, height));
        }
        Some(old) => {
            plan["replaces"] = json!(replace);
            plan["replaces_kind"] = json!(kind(old));
            plan["deletes_text"] = json!(clip(&element_text(old)));
        }
    }
    if let Some(early) = gate_or_dry_run("insert_sheets_chart", &plan, confirm, dry_run, old.is_some()) {
        return Ok(early);
    }
    let oid = new_id();
    let mut requests = vec![json!({"createSheetsChart": {
        "objectId": oid,
        "spreadsheetId": sid,
        "chartId": chart.id,
        "linkingMode": if linked { "LINKED" } else { "NOT_LINKED_IMAGE" },
        "elementProperties": props,
    }})];
    if old.is_some() {
        requests.push(json!({"deleteObject": {"objectId": replace}}));
    }
    batch(api, &pid, requests, Some(&pres)).await?;
    Ok(with(json!({"presentation_id": pid, "object_id": oid}), &plan).into())
}

pub fn defs() -> Vec<ToolDef> {
    let num = || json!({"type": "number"});
    let int = || json!({"type": "integer"});
    let string = || json!({"type": "string"});
    let flag = |default: bool| json!({"type": "boolean", "default": default});
    let tristate = || json!({"type": "boolean"});
    vec![
        ToolDef::new(
            "create_shape",
            CREATE_SHAPE_DOC,
            json!({
                "properties": {
                    "item": string(), "slide": string(),
                    "x": num(), "y": num(), "width": num(), "height": num(),
                    "shape_type": {"type": "string", "default": "TEXT_BOX"},
                    "text": string(),
                    "dry_run": flag(false),
                },
                "required": ["item", "slide", "x", "y", "width", "height"],
            }),
        ),
        ToolDef::new(
            "move_resize_element",
            MOVE_RESIZE_ELEMENT_DOC,
            json!({
                "properties": {
                    "item": string(), "object_id": string(),
                    "x": num(), "y": num(), "width": num(), "height": num(),
                    "dry_run": flag(false),
                },
                "required": ["item", "object_id"],
            }),
        ),
        ToolDef::new(
            "delete_element",
            DELETE_ELEMENT_DOC,
            json!({
                "properties": {
                    "item": string(), "object_id": string(),
                    "confirm": flag(false), "dry_run": flag(false),
                },
                "required": ["item", "object_id"],
            }),
        ),
        ToolDef::new(
            "edit_slide_table",
            EDIT_SLIDE_TABLE_DOC,
            json!({
                "properties": {
                    "item": string(), "object_id": string(), "action": string(),
                    "row": int(), "column": int(),
                    "count": {"type": "integer", "default": 1},
                    "row_span": int(), "column_span": int(),
                    "width": num(),
                    "confirm": flag(false), "dry_run": flag(false),
                },
                "required": ["item", "object_id", "action"],
            }),
        ),
        ToolDef::new(
            "format_slide_element",
            FORMAT_SLIDE_ELEMENT_DOC,
            json!({
                "properties": {
                    "item": string(), "object_id": string(),
                    "row": int(), "column": int(),
                    "match": string(),
                    "bold": tristate(), "italic": tristate(), "underline": tristate(),
                    "font_family": string(), "font_size": num(), "color": string(),
                    "alignment": string(), "fill_color": string(),
                    "dry_run": flag(false),
                },
                "required": ["item", "object_id"],
            }),
        ),
        ToolDef::new(
            "insert_image",
            INSERT_IMAGE_DOC,
            json!({
                "properties": {
                    "item": string(), "url": string(),
                    "slide": string(), "replace": string(),
                    "x": num(), "y": num(), "width": num(), "height": num(),
                    "confirm": flag(false), "dry_run": flag(false),
                },
                "required": ["item", "url"],
            }),
        ),
        ToolDef::new(
            "insert_sheets_chart",
            INSERT_SHEETS_CHART_DOC,
            json!({
                "properties": {
                    "item": string(), "spreadsheet": string(),
                    "slide": string(), "replace": string(),
                    "chart_id": int(),
                    "linked": flag(true),
                    "x": num(), "y": num(), "width": num(), "height": num(),
                    "confirm": flag(false), "dry_run": flag(false),
                },
                "required": ["item", "spreadsheet"],
            }),
        ),
    ]
}

pub async fn dispatch(name: &str, api: &dyn GoogleApi, args: &Args) -> Option<Result<ToolOutput>> {
    Some(match name {
        "create_shape" => create_shape(api, args).await,
        "move_resize_element" => move_resize_element(api, args).await,
        "delete_element" => delete_element(api, args).await,
        "edit_slide_table" => edit_slide_table(api, args).await,
        "format_slide_element" => format_slide_element(api, args).await,
        "insert_image" => insert_image(api, args).await,
        "insert_sheets_chart" => insert_sheets_chart(api, args).await,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    //! Tool-logic tests against the recording fake: the gates and the exact requests built.
    //! Each mirrors a test of the same name in `tests/test_slides_elements.py`.

    use super::*;
    use crate::tools::testing::FakeApi;

    const EMU: f64 = 12700.0;

    fn pid() -> String {
        "P".repeat(30)
    }

    fn sid() -> String {
        "S".repeat(30)
    }

    fn args_for(tool: &str, v: Value) -> Args {
        let def = crate::tools::all_defs().into_iter().find(|d| d.name == tool).unwrap();
        let Value::Object(map) = v else { panic!("test args must be an object") };
        Args::new(tool, Some(map), &def.params()).unwrap()
    }

    async fn call(api: &FakeApi, tool: &str, mut v: Value) -> Result<ToolOutput> {
        v["item"] = json!(pid());
        crate::tools::dispatch(tool, api, &args_for(tool, v)).await
    }

    async fn ok(api: &FakeApi, tool: &str, v: Value) -> Value {
        match call(api, tool, v).await.unwrap() {
            ToolOutput::Json(v) => v,
            ToolOutput::Images(_) => panic!("expected a JSON result"),
        }
    }

    async fn fails(api: &FakeApi, tool: &str, v: Value) -> String {
        call(api, tool, v).await.unwrap_err().to_string()
    }

    fn text(content: &str) -> Value {
        if content.is_empty() {
            json!({})
        } else {
            json!({"textElements": [{"textRun": {"content": format!("{content}\n")}}]})
        }
    }

    fn boxed(mut el: Value, x: f64, y: f64, w: f64, h: f64, extra: Value) -> Value {
        el["size"] = json!({
            "width": {"magnitude": w * EMU, "unit": "EMU"}, "height": {"magnitude": h * EMU, "unit": "EMU"},
        });
        let mut t =
            json!({"scaleX": 1, "scaleY": 1, "translateX": x * EMU, "translateY": y * EMU, "unit": "EMU"});
        merge(&mut t, fields(&extra));
        el["transform"] = t;
        el
    }

    fn shape(oid: &str, t: &str) -> Value {
        json!({"objectId": oid, "shape": {"shapeType": "TEXT_BOX", "text": text(t)}})
    }

    fn cell(t: &str) -> Value {
        json!({ "text": text(t) })
    }

    fn table(oid: &str, grid: Vec<Vec<Value>>) -> Value {
        let rows: Vec<Value> = grid.iter().map(|r| json!({ "tableCells": r })).collect();
        json!({"objectId": oid, "table": {"rows": grid.len(), "columns": grid[0].len(), "tableRows": rows}})
    }

    fn deck() -> Value {
        let mut tab = table(
            "tab",
            vec![
                vec![cell("Q3"), cell("Q4"), cell("Owner")],
                vec![cell("10"), cell(""), cell("Sam")],
                vec![cell(""), cell(""), cell("")],
            ],
        );
        tab["table"]["tableColumns"] = json!([100.0, 100.0, 120.0]
            .iter()
            .map(|w| json!({"columnWidth": {"magnitude": w * EMU, "unit": "EMU"}}))
            .collect::<Vec<_>>());
        let tab = boxed(tab, 20.0, 80.0, 320.0, 90.0, json!({}));
        let mut head = cell("A");
        head["rowSpan"] = json!(2);
        let merged =
            table("mtab", vec![vec![head, cell("B")], vec![cell(""), cell("C")], vec![cell("D"), cell("E")]]);
        json!({
            "revisionId": "rev-1",
            "pageSize": {"width": {"magnitude": 9144000, "unit": "EMU"}, "height": {"magnitude": 5143500, "unit": "EMU"}},
            "slides": [
                {"objectId": "s1", "pageElements": [
                    boxed(shape("title", "Roadmap"), 36.0, 20.0, 648.0, 50.0, json!({})),
                    boxed(shape("box", "Revenue up 😀 Revenue"), 10.0, 10.0, 100.0, 40.0, json!({"scaleX": 2})),
                    boxed(shape("empty", ""), 0.0, 0.0, 50.0, 50.0, json!({})),
                    boxed(shape("tilted", "x"), 0.0, 0.0, 50.0, 50.0, json!({"shearX": 0.5})),
                    boxed(json!({"objectId": "pic", "image": {}}), 400.0, 100.0, 200.0, 150.0, json!({})),
                    {"objectId": "grp",
                     "elementGroup": {"children": [boxed(shape("kid", "inside"), 1.0, 1.0, 5.0, 5.0, json!({}))]},
                     "transform": {"scaleX": 1, "scaleY": 1, "unit": "EMU"}},
                ]},
                {"objectId": "s2", "pageElements": [tab, merged]},
            ],
        })
    }

    fn api() -> FakeApi {
        let api = FakeApi::new();
        // Each test makes at most a handful of reads; queue enough copies of the deck for all.
        for _ in 0..8 {
            api.on("slides_get", deck());
        }
        api
    }

    fn with_charts(api: &FakeApi, specs: &[(i64, &str)]) {
        let charts: Vec<Value> =
            specs.iter().map(|(id, t)| json!({"chartId": id, "spec": {"title": t}})).collect();
        for _ in 0..4 {
            api.on("sheets_get", json!({"sheets": [{"properties": {"title": "Data"}, "charts": charts}]}));
        }
    }

    fn body(api: &FakeApi) -> Value {
        api.last("slides_batch_update")["body"].clone()
    }

    fn requests(api: &FakeApi) -> Vec<Value> {
        body(api)["requests"].as_array().unwrap().clone()
    }

    fn wrote(api: &FakeApi) -> bool {
        api.call_count("slides_batch_update") > 0
    }

    fn first_key(v: &Value) -> String {
        v.as_object().unwrap().keys().next().unwrap().clone()
    }

    // ---- read_presentation geometry -----------------------------------------------------------

    #[tokio::test]
    async fn read_presentation_geometry_reports_points_and_the_page_size() {
        let api = api();
        let out = ok(&api, "read_presentation", json!({"geometry": true})).await;
        assert_eq!(out["page_size"], json!({"width": 720.0, "height": 405.0}));
        let c = out["content"].as_str().unwrap();
        assert!(c.contains("- [TEXT_BOX] id=title @36,20 648x50pt: Roadmap"), "{c}");
        assert!(c.contains("id=box @10,10 200x40pt:"));
        assert!(c.contains("id=tilted @0,0 50x50pt rotated:"));
        assert!(c.contains("- [IMAGE] id=pic @400,100 200x150pt"));
        assert!(c.contains("- [GROUP] id=grp @0,0 (1 children)"));
    }

    #[tokio::test]
    async fn geometry_absorbs_the_scale_rounding_slides_applies_to_created_elements() {
        // What Slides stored for create_shape(width=200, height=50): base 3,000,000 EMU, 4-dp scales.
        let mut d = deck();
        d["slides"][0]["pageElements"].as_array_mut().unwrap().push(json!({
            "objectId": "made", "shape": {"shapeType": "TEXT_BOX"},
            "size": {"width": {"magnitude": 3000000, "unit": "EMU"}, "height": {"magnitude": 3000000, "unit": "EMU"}},
            "transform": {"scaleX": 0.8467, "scaleY": 0.2117, "translateX": 1270000, "translateY": 1524000, "unit": "EMU"},
        }));
        let api = FakeApi::new();
        api.on("slides_get", d);
        let out = ok(&api, "read_presentation", json!({"geometry": true})).await;
        assert!(out["content"].as_str().unwrap().contains("id=made @100,120 200x50pt:"));
    }

    #[tokio::test]
    async fn read_presentation_without_geometry_is_unchanged() {
        let api = api();
        let out = ok(&api, "read_presentation", json!({})).await;
        let c = out["content"].as_str().unwrap();
        assert!(c.contains("- [TEXT_BOX] id=title: Roadmap") && !c.contains('@'));
    }

    // ---- create_shape -------------------------------------------------------------------------

    #[tokio::test]
    async fn create_shape_creates_and_fills_the_same_new_id_in_one_pinned_batch() {
        let api = api();
        let out = ok(
            &api,
            "create_shape",
            json!({"slide": "2", "x": 10, "y": 20, "width": 300, "height": 40, "shape_type": "rectangle", "text": "Hello"}),
        )
        .await;
        let oid = out["object_id"].as_str().unwrap().to_string();
        assert!(oid.starts_with("gmcp_") && out["slide_id"] == "s2");
        assert_eq!(body(&api)["writeControl"], json!({"requiredRevisionId": "rev-1"}));
        let reqs = requests(&api);
        assert_eq!(
            reqs[0],
            json!({"createShape": {"objectId": oid, "shapeType": "RECTANGLE", "elementProperties": {
                "pageObjectId": "s2",
                "size": {"width": {"magnitude": 300.0, "unit": "PT"}, "height": {"magnitude": 40.0, "unit": "PT"}},
                "transform": {"scaleX": 1, "scaleY": 1, "translateX": 10.0, "translateY": 20.0, "unit": "PT"},
            }}})
        );
        assert_eq!(reqs[1], json!({"insertText": {"objectId": oid, "insertionIndex": 0, "text": "Hello"}}));
    }

    #[tokio::test]
    async fn create_shape_without_text_sends_only_the_create() {
        let api = api();
        ok(&api, "create_shape", json!({"slide": "s1", "x": 0, "y": 0, "width": 10, "height": 10})).await;
        let kinds: Vec<String> = requests(&api).iter().map(first_key).collect();
        assert_eq!(kinds, ["createShape"]);
    }

    #[tokio::test]
    async fn create_shape_validates_before_writing() {
        let api = api();
        let geo = |extra: Value| {
            let mut v = json!({"slide": "1", "x": 0, "y": 0, "width": 10, "height": 10});
            merge(&mut v, fields(&extra));
            v
        };
        assert!(fails(&api, "create_shape", geo(json!({"width": 0}))).await.contains("greater than 0"));
        assert!(fails(&api, "create_shape", geo(json!({"shape_type": "round rect"})))
            .await
            .contains("shape_type"));
        assert!(fails(&api, "create_shape", geo(json!({"slide": "9"}))).await.contains("out of range"));
        assert_eq!(ok(&api, "create_shape", geo(json!({"dry_run": true}))).await["dry_run"], true);
        assert!(!wrote(&api));
    }

    // ---- move_resize_element ------------------------------------------------------------------

    fn transform(api: &FakeApi) -> Value {
        let reqs = requests(api);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["updatePageElementTransform"]["applyMode"], "ABSOLUTE");
        reqs[0]["updatePageElementTransform"]["transform"].clone()
    }

    #[tokio::test]
    async fn moving_keeps_the_scale_and_the_untouched_coordinate() {
        let api = api();
        ok(&api, "move_resize_element", json!({"object_id": "box", "x": 50})).await;
        assert_eq!(
            transform(&api),
            json!({"scaleX": 2.0, "scaleY": 1.0, "shearX": 0.0, "shearY": 0.0, "translateX": 50.0, "translateY": 10.0, "unit": "PT"})
        );
    }

    #[tokio::test]
    async fn resizing_rescales_the_intrinsic_size_to_the_requested_visual_size() {
        let api = api();
        let out =
            ok(&api, "move_resize_element", json!({"object_id": "box", "width": 50, "height": 80})).await;
        let t = transform(&api);
        assert_eq!((t["scaleX"].as_f64(), t["scaleY"].as_f64()), (Some(0.5), Some(2.0)));
        assert_eq!(out["before"], json!({"x": 10.0, "y": 10.0, "width": 200.0, "height": 40.0}));
        assert_eq!(out["after"], json!({"x": 10.0, "y": 10.0, "width": 50.0, "height": 80.0}));
    }

    #[tokio::test]
    async fn move_resize_refuses_what_it_cannot_do_safely() {
        let api = api();
        let cases = [
            (json!({"object_id": "tilted", "width": 10}), "rotated"),
            (json!({"object_id": "tab", "width": 10}), "column widths"),
            (json!({"object_id": "kid", "x": 1}), "inside a group"),
            (json!({"object_id": "grp", "width": 10}), "no size"),
            (json!({"object_id": "box"}), "nothing to change"),
            (json!({"object_id": "s1", "x": 1}), "is a slide"),
        ];
        for (args, want) in cases {
            let e = fails(&api, "move_resize_element", args).await;
            assert!(e.contains(want), "{e} lacks {want}");
        }
        assert!(!wrote(&api));
    }

    #[tokio::test]
    async fn a_rotated_element_can_still_be_moved() {
        let api = api();
        ok(&api, "move_resize_element", json!({"object_id": "tilted", "x": 5, "y": 6})).await;
        let t = transform(&api);
        assert_eq!(
            (t["shearX"].as_f64(), t["translateX"].as_f64(), t["translateY"].as_f64()),
            (Some(0.5), Some(5.0), Some(6.0))
        );
    }

    #[tokio::test]
    async fn move_resize_dry_run_reports_without_writing() {
        let api = api();
        let out =
            ok(&api, "move_resize_element", json!({"object_id": "title", "y": 100, "dry_run": true})).await;
        assert_eq!(
            (out["dry_run"].clone(), out["after"]["y"].as_f64(), out["before"]["y"].as_f64()),
            (json!(true), Some(100.0), Some(20.0))
        );
        assert!(!wrote(&api));
    }

    // ---- delete_element -----------------------------------------------------------------------

    #[tokio::test]
    async fn delete_element_gates_with_a_preview_then_deletes_only_that_element() {
        let api = api();
        let gate = ok(&api, "delete_element", json!({"object_id": "title"})).await;
        assert_eq!(gate["status"], "confirmation_required");
        assert_eq!(
            gate["impact"],
            json!({"slide_number": 1, "object_id": "title", "kind": "shape", "elements": 1, "deletes_text": "Roadmap"})
        );
        assert!(!wrote(&api));
        ok(&api, "delete_element", json!({"object_id": "title", "confirm": true})).await;
        assert_eq!(requests(&api), [json!({"deleteObject": {"objectId": "title"}})]);
        assert_eq!(body(&api)["writeControl"], json!({"requiredRevisionId": "rev-1"}));
    }

    #[tokio::test]
    async fn deleting_a_group_previews_its_children() {
        let api = api();
        let impact = ok(&api, "delete_element", json!({"object_id": "grp"})).await["impact"].clone();
        assert_eq!(
            (impact["kind"].clone(), impact["elements"].clone(), impact["deletes_text"].clone()),
            (json!("group"), json!(2), json!("inside"))
        );
    }

    #[tokio::test]
    async fn delete_element_refuses_a_slide_id() {
        let api = api();
        assert!(fails(&api, "delete_element", json!({"object_id": "s2", "confirm": true}))
            .await
            .contains("is a slide"));
        assert!(!wrote(&api));
    }

    // ---- edit_slide_table ---------------------------------------------------------------------

    fn table_args(action: &str, extra: Value) -> Value {
        let mut v = json!({"object_id": "tab", "action": action});
        merge(&mut v, fields(&extra));
        v
    }

    #[tokio::test]
    async fn insert_rows_goes_above_the_row_it_displaces_or_below_the_last_to_append() {
        let api = api();
        ok(&api, "edit_slide_table", table_args("insert_rows", json!({"row": 1, "count": 2}))).await;
        assert_eq!(
            requests(&api),
            [
                json!({"insertTableRows": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 1, "columnIndex": 0}, "insertBelow": false, "number": 2}})
            ]
        );
        ok(&api, "edit_slide_table", table_args("insert_columns", json!({"column": 3}))).await;
        assert_eq!(
            requests(&api),
            [
                json!({"insertTableColumns": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 0, "columnIndex": 2}, "insertBelow": true, "number": 1}})
            ]
        );
    }

    #[tokio::test]
    async fn insert_validates_index_and_count() {
        let api = api();
        assert!(fails(&api, "edit_slide_table", table_args("insert_rows", json!({"row": 4})))
            .await
            .contains("out of range"));
        assert!(fails(&api, "edit_slide_table", table_args("insert_rows", json!({"row": 0, "count": 21})))
            .await
            .contains("between 1 and 20"));
        assert!(!wrote(&api));
    }

    #[tokio::test]
    async fn deleting_rows_with_text_gates_then_deletes_the_same_index_once_per_row() {
        let api = api();
        let gate =
            ok(&api, "edit_slide_table", table_args("delete_rows", json!({"row": 1, "count": 2}))).await;
        assert_eq!(
            (gate["status"].clone(), gate["impact"]["deletes_text"].clone()),
            (json!("confirmation_required"), json!("10\nSam"))
        );
        assert!(!wrote(&api));
        ok(
            &api,
            "edit_slide_table",
            table_args("delete_rows", json!({"row": 1, "count": 2, "confirm": true})),
        )
        .await;
        let one = json!({"deleteTableRow": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 1, "columnIndex": 0}}});
        assert_eq!(requests(&api), [one.clone(), one]);
    }

    #[tokio::test]
    async fn deleting_an_empty_row_or_column_needs_no_confirm() {
        let api = api();
        let out = ok(&api, "edit_slide_table", table_args("delete_rows", json!({"row": 2}))).await;
        assert_eq!(out["updated"], true);
        assert_eq!(
            requests(&api),
            [
                json!({"deleteTableRow": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 2, "columnIndex": 0}}})
            ]
        );
    }

    #[tokio::test]
    async fn delete_refuses_merged_cells_and_deleting_the_whole_table() {
        let api = api();
        let mut merged = table_args("delete_rows", json!({"row": 1, "confirm": true}));
        merged["object_id"] = json!("mtab");
        assert!(fails(&api, "edit_slide_table", merged.clone())
            .await
            .contains("merged cell at row 0, column 0"));
        assert!(fails(
            &api,
            "edit_slide_table",
            table_args("delete_columns", json!({"column": 0, "count": 3, "confirm": true}))
        )
        .await
        .contains("delete_element"));
        merged["row"] = json!(2);
        ok(&api, "edit_slide_table", merged).await;
        assert_eq!(requests(&api).len(), 1);
    }

    #[tokio::test]
    async fn merge_gates_when_it_would_join_text_and_sends_the_block() {
        let api = api();
        let args = table_args("merge_cells", json!({"row": 0, "column": 0, "column_span": 2}));
        let gate = ok(&api, "edit_slide_table", args.clone()).await;
        assert_eq!(
            (gate["status"].clone(), gate["impact"]["joins_text"].clone()),
            (json!("confirmation_required"), json!("Q3\nQ4"))
        );
        let mut confirmed = args;
        confirmed["confirm"] = json!(true);
        ok(&api, "edit_slide_table", confirmed).await;
        assert_eq!(
            requests(&api),
            [
                json!({"mergeTableCells": {"objectId": "tab", "tableRange": {"location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 1, "columnSpan": 2}}})
            ]
        );
    }

    #[tokio::test]
    async fn merging_cells_with_at_most_one_text_needs_no_confirm() {
        let api = api();
        let out = ok(
            &api,
            "edit_slide_table",
            table_args("merge_cells", json!({"row": 1, "column": 1, "row_span": 2})),
        )
        .await;
        assert_eq!(out["updated"], true);
    }

    #[tokio::test]
    async fn unmerge_defaults_to_the_merged_cells_own_span() {
        let api = api();
        let mut args = table_args("unmerge_cells", json!({"row": 0, "column": 0}));
        args["object_id"] = json!("mtab");
        ok(&api, "edit_slide_table", args.clone()).await;
        assert_eq!(
            requests(&api),
            [
                json!({"unmergeTableCells": {"objectId": "mtab", "tableRange": {"location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 2, "columnSpan": 1}}})
            ]
        );
        args["column"] = json!(1);
        assert!(fails(&api, "edit_slide_table", args).await.contains("not merged"));
    }

    #[tokio::test]
    async fn set_column_width_targets_one_column_or_all_and_enforces_the_minimum() {
        let api = api();
        let out =
            ok(&api, "edit_slide_table", table_args("set_column_width", json!({"column": 2, "width": 150})))
                .await;
        assert_eq!(out["before"].as_f64(), Some(120.0));
        assert_eq!(
            requests(&api),
            [json!({"updateTableColumnProperties": {
                "objectId": "tab", "tableColumnProperties": {"columnWidth": {"magnitude": 150.0, "unit": "PT"}},
                "fields": "columnWidth", "columnIndices": [2]}})]
        );
        ok(&api, "edit_slide_table", table_args("set_column_width", json!({"width": 40}))).await;
        assert!(requests(&api)[0]["updateTableColumnProperties"].get("columnIndices").is_none());
        assert!(fails(&api, "edit_slide_table", table_args("set_column_width", json!({"width": 20})))
            .await
            .contains("at least 32"));
    }

    #[tokio::test]
    async fn edit_slide_table_rejects_unknown_actions_stray_arguments_and_non_tables() {
        let api = api();
        assert!(fails(&api, "edit_slide_table", table_args("add_rows", json!({"row": 0})))
            .await
            .contains("unknown action"));
        assert!(fails(&api, "edit_slide_table", table_args("insert_rows", json!({"row": 0, "width": 50})))
            .await
            .contains("does not take width"));
        let mut not_table = table_args("insert_rows", json!({"row": 0}));
        not_table["object_id"] = json!("title");
        assert!(fails(&api, "edit_slide_table", not_table).await.contains("not a table"));
        assert!(!wrote(&api));
    }

    // ---- format_slide_element -----------------------------------------------------------------

    fn fmt(object_id: &str, extra: Value) -> Value {
        let mut v = json!({ "object_id": object_id });
        merge(&mut v, fields(&extra));
        v
    }

    #[tokio::test]
    async fn formatting_a_shape_styles_all_its_text_with_an_exact_field_mask() {
        let api = api();
        let out = ok(
            &api,
            "format_slide_element",
            fmt("title", json!({"bold": true, "font_size": 18, "color": "#ff0000", "font_family": "Roboto"})),
        )
        .await;
        assert_eq!(
            out["applies"],
            json!({"bold": true, "font_family": "Roboto", "font_size": 18.0, "color": "#ff0000"})
        );
        assert_eq!(
            requests(&api),
            [json!({"updateTextStyle": {
                "objectId": "title",
                "textRange": {"type": "ALL"},
                "style": {
                    "bold": true,
                    "fontFamily": "Roboto",
                    "fontSize": {"magnitude": 18.0, "unit": "PT"},
                    "foregroundColor": {"opaqueColor": {"rgbColor": {"red": 1.0, "green": 0.0, "blue": 0.0}}},
                },
                "fields": "bold,fontFamily,fontSize,foregroundColor",
            }})]
        );
    }

    #[tokio::test]
    async fn match_styles_each_occurrence_at_utf16_indexes() {
        let api = api();
        let out =
            ok(&api, "format_slide_element", fmt("box", json!({"match": "Revenue", "italic": true}))).await;
        assert_eq!(out["occurrences"], 2);
        // "Revenue up 😀 " is 13 code points but 14 UTF-16 code units: the emoji is a surrogate pair.
        let ranges: Vec<Value> =
            requests(&api).iter().map(|r| r["updateTextStyle"]["textRange"].clone()).collect();
        assert_eq!(
            ranges,
            [
                json!({"type": "FIXED_RANGE", "startIndex": 0, "endIndex": 7}),
                json!({"type": "FIXED_RANGE", "startIndex": 14, "endIndex": 21}),
            ]
        );
    }

    #[tokio::test]
    async fn alignment_and_fill_send_paragraph_and_shape_updates() {
        let api = api();
        ok(
            &api,
            "format_slide_element",
            fmt("title", json!({"alignment": "center", "fill_color": "#00ff00"})),
        )
        .await;
        assert_eq!(
            requests(&api),
            [
                json!({"updateShapeProperties": {
                    "objectId": "title",
                    "shapeProperties": {"shapeBackgroundFill": {"solidFill": {"color": {"rgbColor": {"red": 0.0, "green": 1.0, "blue": 0.0}}}}},
                    "fields": "shapeBackgroundFill.solidFill.color",
                }}),
                json!({"updateParagraphStyle": {
                    "objectId": "title", "textRange": {"type": "ALL"}, "style": {"alignment": "CENTER"}, "fields": "alignment",
                }}),
            ]
        );
    }

    #[tokio::test]
    async fn a_table_row_is_styled_cell_by_cell_and_filled_as_one_range() {
        let api = api();
        let out = ok(
            &api,
            "format_slide_element",
            fmt("tab", json!({"row": 0, "bold": true, "fill_color": "#000000"})),
        )
        .await;
        assert_eq!(out["cells"], 3);
        let reqs = requests(&api);
        assert_eq!(
            reqs[0]["updateTableCellProperties"]["tableRange"],
            json!({"location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 1, "columnSpan": 3})
        );
        let cells: Vec<Value> =
            reqs[1..].iter().map(|r| r["updateTextStyle"]["cellLocation"].clone()).collect();
        assert_eq!(cells, (0..3).map(|c| json!({"rowIndex": 0, "columnIndex": c})).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn empty_cells_are_skipped_for_text_but_still_filled() {
        let api = api();
        let out = ok(
            &api,
            "format_slide_element",
            fmt("tab", json!({"column": 1, "bold": true, "fill_color": "#ffffff"})),
        )
        .await;
        assert_eq!(out["skipped_empty"], 2);
        let kinds: Vec<String> = requests(&api).iter().map(first_key).collect();
        assert_eq!(kinds, ["updateTableCellProperties", "updateTextStyle"]);
    }

    #[tokio::test]
    async fn format_refuses_nothing_to_do() {
        let api = api();
        let cases = [
            (fmt("title", json!({})), "nothing to format"),
            (fmt("empty", json!({"bold": true})), "no text to style"),
            (fmt("title", json!({"match": "roadmap", "bold": true})), "no match"),
            (fmt("pic", json!({"bold": true})), "only shapes"),
            (fmt("title", json!({"color": "red"})), "hex"),
            (fmt("title", json!({"match": "Road", "fill_color": "#000000"})), "fill_color always covers"),
        ];
        for (args, want) in cases {
            let e = fails(&api, "format_slide_element", args).await;
            assert!(e.contains(want), "{e} lacks {want}");
        }
        assert!(!wrote(&api));
    }

    #[tokio::test]
    async fn format_dry_run_does_not_write() {
        let api = api();
        assert_eq!(
            ok(&api, "format_slide_element", fmt("title", json!({"bold": true, "dry_run": true}))).await
                ["dry_run"],
            true
        );
        assert!(!wrote(&api));
    }

    // ---- insert_image -------------------------------------------------------------------------

    #[tokio::test]
    async fn adding_an_image_needs_no_confirm_and_sends_the_url_and_box() {
        let api = api();
        let out = ok(
            &api,
            "insert_image",
            json!({"url": "https://example.com/a.png", "slide": "1", "x": 1, "y": 2, "width": 30, "height": 40}),
        )
        .await;
        assert!(out["object_id"].as_str().unwrap().starts_with("gmcp_"));
        let reqs = requests(&api);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["createImage"]["url"], "https://example.com/a.png");
        assert_eq!(
            reqs[0]["createImage"]["elementProperties"]["size"]["width"],
            json!({"magnitude": 30.0, "unit": "PT"})
        );
    }

    #[tokio::test]
    async fn replacing_an_image_gates_then_keeps_its_frame() {
        let api = api();
        let args = json!({"url": "https://example.com/b.png", "replace": "pic"});
        assert_eq!(ok(&api, "insert_image", args.clone()).await["status"], "confirmation_required");
        assert!(!wrote(&api));
        let mut confirmed = args;
        confirmed["confirm"] = json!(true);
        ok(&api, "insert_image", confirmed).await;
        assert_eq!(
            requests(&api),
            [
                json!({"replaceImage": {"imageObjectId": "pic", "url": "https://example.com/b.png", "imageReplaceMethod": "CENTER_INSIDE"}})
            ]
        );
    }

    #[tokio::test]
    async fn insert_image_validates_the_target_and_url() {
        let api = api();
        let url = "https://example.com/a.png";
        let long = format!("https://example.com/{}", "a".repeat(2100));
        let cases = [
            (json!({"url": url}), "exactly one"),
            (json!({"url": url, "slide": "1", "replace": "pic"}), "exactly one"),
            (json!({"url": url, "replace": "title", "confirm": true}), "not an image"),
            (
                json!({"url": url, "replace": "pic", "x": 1, "y": 1, "confirm": true}),
                "apply only when adding",
            ),
            (json!({"url": "file:///etc/passwd", "slide": "1"}), "http"),
            (json!({"url": long, "slide": "1"}), "2048-byte"),
        ];
        for (args, want) in cases {
            let e = fails(&api, "insert_image", args).await;
            assert!(e.contains(want), "{e} lacks {want}");
        }
        assert!(!wrote(&api));
    }

    // ---- insert_sheets_chart ------------------------------------------------------------------

    #[tokio::test]
    async fn a_lone_chart_is_picked_and_inserted_linked() {
        let api = api();
        with_charts(&api, &[(42, "Revenue")]);
        let out = ok(
            &api,
            "insert_sheets_chart",
            json!({"spreadsheet": sid(), "slide": "2", "x": 0, "y": 0, "width": 300, "height": 200}),
        )
        .await;
        assert_eq!((out["chart_id"].clone(), out["chart_title"].clone()), (json!(42), json!("Revenue")));
        let reqs = requests(&api);
        assert_eq!(reqs.len(), 1);
        let c = &reqs[0]["createSheetsChart"];
        assert_eq!(
            (c["spreadsheetId"].clone(), c["chartId"].clone(), c["linkingMode"].clone()),
            (json!(sid()), json!(42), json!("LINKED"))
        );
        assert_eq!(c["elementProperties"]["pageObjectId"], "s2");
    }

    #[tokio::test]
    async fn several_charts_without_chart_id_are_listed_instead_of_guessed() {
        let api = api();
        with_charts(&api, &[(1, "Revenue"), (2, "")]);
        let e = fails(&api, "insert_sheets_chart", json!({"spreadsheet": sid(), "slide": "1"})).await;
        assert!(e.contains("has 2 charts: 1 (Revenue, tab Data); 2 (untitled, tab Data)"), "{e}");
        let e =
            fails(&api, "insert_sheets_chart", json!({"spreadsheet": sid(), "slide": "1", "chart_id": 7}))
                .await;
        assert!(e.contains("no chart 7"));
        assert!(!wrote(&api));
    }

    #[tokio::test]
    async fn replacing_with_a_chart_gates_then_takes_the_frame_and_deletes_the_old_element() {
        let api = api();
        with_charts(&api, &[(5, "Pipeline")]);
        let args = json!({"spreadsheet": sid(), "replace": "pic", "linked": false});
        let gate = ok(&api, "insert_sheets_chart", args.clone()).await;
        assert_eq!(
            (gate["status"].clone(), gate["impact"]["replaces_kind"].clone()),
            (json!("confirmation_required"), json!("image"))
        );
        assert!(!wrote(&api));
        let mut confirmed = args;
        confirmed["confirm"] = json!(true);
        ok(&api, "insert_sheets_chart", confirmed).await;
        let reqs = requests(&api);
        let pic = &deck()["slides"][0]["pageElements"][4];
        assert_eq!(reqs[0]["createSheetsChart"]["linkingMode"], "NOT_LINKED_IMAGE");
        assert_eq!(
            reqs[0]["createSheetsChart"]["elementProperties"],
            json!({"pageObjectId": "s1", "size": pic["size"], "transform": pic["transform"]})
        );
        assert_eq!(reqs[1], json!({"deleteObject": {"objectId": "pic"}}));
    }
}
