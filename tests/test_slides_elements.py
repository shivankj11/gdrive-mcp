"""Slides element-tool tests with stubbed Slides and Sheets services: the gates and the exact requests."""

from unittest.mock import MagicMock

import pytest

from gdrive_mcp.tools import slides as sl
from gdrive_mcp.tools import slides_elements as se

PID = "P" * 30
SID = "S" * 30
EMU = 12700  # per point


def _text(content: str) -> dict:
    return {"textElements": [{"textRun": {"content": content}}]} if content else {}


def _shape(oid: str, text: str = "", **extra) -> dict:
    return {"objectId": oid, "shape": {"shapeType": "TEXT_BOX", "text": _text(text + "\n" if text else "")}, **extra}


def _cell(text: str = "", **spans) -> dict:
    return {"text": _text(text + "\n" if text else ""), **spans}


def _table(oid: str, grid: list[list[dict]], widths: list[float] | None = None) -> dict:
    table = {"rows": len(grid), "columns": len(grid[0]), "tableRows": [{"tableCells": row} for row in grid]}
    if widths:
        table["tableColumns"] = [{"columnWidth": {"magnitude": w * EMU, "unit": "EMU"}} for w in widths]
    return {"objectId": oid, "table": table}


def _box(x: float, y: float, w: float, h: float, **transform) -> dict:
    """An element's size/transform as Slides reports them: in EMU, scale folded into the transform."""
    return {
        "size": {"width": {"magnitude": w * EMU, "unit": "EMU"}, "height": {"magnitude": h * EMU, "unit": "EMU"}},
        "transform": {"scaleX": 1, "scaleY": 1, "translateX": x * EMU, "translateY": y * EMU, "unit": "EMU", **transform},
    }


def _deck() -> dict:
    grid = [
        [_cell("Q3"), _cell("Q4"), _cell("Owner")],
        [_cell("10"), _cell(""), _cell("Sam")],
        [_cell(""), _cell(""), _cell("")],
    ]
    merged = [[_cell("A", rowSpan=2), _cell("B")], [_cell(""), _cell("C")], [_cell("D"), _cell("E")]]
    return {
        "revisionId": "rev-1",
        "pageSize": {"width": {"magnitude": 9144000, "unit": "EMU"}, "height": {"magnitude": 5143500, "unit": "EMU"}},
        "slides": [
            {
                "objectId": "s1",
                "pageElements": [
                    _shape("title", "Roadmap", **_box(36, 20, 648, 50)),
                    _shape("box", "Revenue up 😀 Revenue", **_box(10, 10, 100, 40, scaleX=2)),
                    _shape("empty", "", **_box(0, 0, 50, 50)),
                    _shape("tilted", "x", **_box(0, 0, 50, 50, shearX=0.5)),
                    {"objectId": "pic", "image": {}, **_box(400, 100, 200, 150)},
                    {"objectId": "grp", "elementGroup": {"children": [_shape("kid", "inside", **_box(1, 1, 5, 5))]},
                     "transform": {"scaleX": 1, "scaleY": 1, "unit": "EMU"}},
                ],
            },
            {
                "objectId": "s2",
                "pageElements": [
                    {**_table("tab", grid, widths=[100, 100, 120]), **_box(20, 80, 320, 90)},
                    _table("mtab", merged),
                ],
            },
        ],
    }


@pytest.fixture
def svc(monkeypatch):
    s = MagicMock()
    s.presentations.return_value.get.return_value.execute.return_value = _deck()
    monkeypatch.setattr(sl, "slides", lambda: s)
    monkeypatch.setattr(se, "_new_id", lambda: "gmcp_new")
    return s


@pytest.fixture
def charts(monkeypatch):
    sh = MagicMock()
    monkeypatch.setattr(se, "sheets", lambda: sh)

    def set_charts(*specs):
        sh.spreadsheets.return_value.get.return_value.execute.return_value = {
            "sheets": [{"properties": {"title": "Data"}, "charts": [
                {"chartId": cid, "spec": {"title": title}} for cid, title in specs
            ]}]
        }
    return set_charts


def _body(svc) -> dict:
    return svc.presentations.return_value.batchUpdate.call_args.kwargs["body"]


def _requests(svc) -> list:
    return _body(svc)["requests"]


def _wrote(svc) -> bool:
    return svc.presentations.return_value.batchUpdate.called


# ---- read_presentation geometry ---------------------------------------------------------------

def test_read_presentation_geometry_reports_points_and_the_page_size(svc):
    out = sl.read_presentation(PID, geometry=True)
    assert out["page_size"] == {"width": 720.0, "height": 405.0}
    c = out["content"]
    assert "- [TEXT_BOX] id=title @36,20 648x50pt: Roadmap" in c
    assert "id=box @10,10 200x40pt:" in c  # the visual width is the intrinsic width times scaleX
    assert "id=tilted @0,0 50x50pt rotated:" in c
    assert "- [IMAGE] id=pic @400,100 200x150pt" in c
    assert "- [GROUP] id=grp @0,0 (1 children)" in c  # a group has no size of its own


def test_geometry_absorbs_the_scale_rounding_slides_applies_to_created_elements(svc):
    # What Slides stored for create_shape(width=200, height=50): base 3,000,000 EMU, 4-dp scales.
    deck = _deck()
    deck["slides"][0]["pageElements"].append({
        "objectId": "made", "shape": {"shapeType": "TEXT_BOX"},
        "size": {"width": {"magnitude": 3000000, "unit": "EMU"}, "height": {"magnitude": 3000000, "unit": "EMU"}},
        "transform": {"scaleX": 0.8467, "scaleY": 0.2117, "translateX": 1270000, "translateY": 1524000, "unit": "EMU"},
    })
    svc.presentations.return_value.get.return_value.execute.return_value = deck
    assert "id=made @100,120 200x50pt:" in sl.read_presentation(PID, geometry=True)["content"]


def test_read_presentation_without_geometry_is_unchanged(svc):
    c = sl.read_presentation(PID)["content"]
    assert "- [TEXT_BOX] id=title: Roadmap" in c and "@" not in c


# ---- create_shape -----------------------------------------------------------------------------

def test_create_shape_creates_and_fills_the_same_new_id_in_one_pinned_batch(svc):
    out = se.create_shape(PID, "2", 10, 20, 300, 40, shape_type="rectangle", text="Hello")
    assert out["object_id"] == "gmcp_new" and out["slide_id"] == "s2"
    assert _body(svc)["writeControl"] == {"requiredRevisionId": "rev-1"}
    create, insert = _requests(svc)
    assert create == {"createShape": {"objectId": "gmcp_new", "shapeType": "RECTANGLE", "elementProperties": {
        "pageObjectId": "s2",
        "size": {"width": {"magnitude": 300, "unit": "PT"}, "height": {"magnitude": 40, "unit": "PT"}},
        "transform": {"scaleX": 1, "scaleY": 1, "translateX": 10, "translateY": 20, "unit": "PT"},
    }}}
    assert insert == {"insertText": {"objectId": "gmcp_new", "insertionIndex": 0, "text": "Hello"}}


def test_create_shape_without_text_sends_only_the_create(svc):
    se.create_shape(PID, "s1", 0, 0, 10, 10)
    assert [next(iter(r)) for r in _requests(svc)] == ["createShape"]


def test_create_shape_validates_before_writing(svc):
    with pytest.raises(RuntimeError, match="greater than 0"):
        se.create_shape(PID, "1", 0, 0, 0, 10)
    with pytest.raises(RuntimeError, match="shape_type"):
        se.create_shape(PID, "1", 0, 0, 10, 10, shape_type="round rect")
    with pytest.raises(RuntimeError, match="out of range"):
        se.create_shape(PID, "9", 0, 0, 10, 10)
    assert se.create_shape(PID, "1", 0, 0, 10, 10, dry_run=True)["dry_run"] is True
    assert not _wrote(svc)


# ---- move_resize_element ----------------------------------------------------------------------

def _transform(svc) -> dict:
    (req,) = _requests(svc)
    assert req["updatePageElementTransform"]["applyMode"] == "ABSOLUTE"
    return req["updatePageElementTransform"]["transform"]


def test_moving_keeps_the_scale_and_the_untouched_coordinate(svc):
    se.move_resize_element(PID, "box", x=50)
    assert _transform(svc) == {
        "scaleX": 2, "scaleY": 1, "shearX": 0.0, "shearY": 0.0, "translateX": 50, "translateY": 10.0, "unit": "PT",
    }


def test_resizing_rescales_the_intrinsic_size_to_the_requested_visual_size(svc):
    out = se.move_resize_element(PID, "box", width=50, height=80)
    t = _transform(svc)
    assert t["scaleX"] == 0.5 and t["scaleY"] == 2  # intrinsic 100x40pt
    assert out["before"] == {"x": 10.0, "y": 10.0, "width": 200.0, "height": 40.0}
    assert out["after"] == {"x": 10.0, "y": 10.0, "width": 50, "height": 80}


def test_move_resize_refuses_what_it_cannot_do_safely(svc):
    with pytest.raises(RuntimeError, match="rotated"):
        se.move_resize_element(PID, "tilted", width=10)
    with pytest.raises(RuntimeError, match="column widths"):
        se.move_resize_element(PID, "tab", width=10)
    with pytest.raises(RuntimeError, match="inside a group"):
        se.move_resize_element(PID, "kid", x=1)
    with pytest.raises(RuntimeError, match="no size"):
        se.move_resize_element(PID, "grp", width=10)
    with pytest.raises(RuntimeError, match="nothing to change"):
        se.move_resize_element(PID, "box")
    with pytest.raises(RuntimeError, match="is a slide"):
        se.move_resize_element(PID, "s1", x=1)
    assert not _wrote(svc)


def test_a_rotated_element_can_still_be_moved(svc):
    se.move_resize_element(PID, "tilted", x=5, y=6)
    t = _transform(svc)
    assert (t["shearX"], t["translateX"], t["translateY"]) == (0.5, 5, 6)


def test_move_resize_dry_run_reports_without_writing(svc):
    out = se.move_resize_element(PID, "title", y=100, dry_run=True)
    assert out["dry_run"] is True and out["after"]["y"] == 100 and out["before"]["y"] == 20
    assert not _wrote(svc)


# ---- delete_element ---------------------------------------------------------------------------

def test_delete_element_gates_with_a_preview_then_deletes_only_that_element(svc):
    gate = se.delete_element(PID, "title")
    assert gate["status"] == "confirmation_required"
    assert gate["impact"] == {"slide_number": 1, "object_id": "title", "kind": "shape", "elements": 1, "deletes_text": "Roadmap"}
    assert not _wrote(svc)
    se.delete_element(PID, "title", confirm=True)
    assert _requests(svc) == [{"deleteObject": {"objectId": "title"}}]
    assert _body(svc)["writeControl"] == {"requiredRevisionId": "rev-1"}


def test_deleting_a_group_previews_its_children(svc):
    impact = se.delete_element(PID, "grp")["impact"]
    assert impact["kind"] == "group" and impact["elements"] == 2 and impact["deletes_text"] == "inside"


def test_delete_element_refuses_a_slide_id(svc):
    with pytest.raises(RuntimeError, match="is a slide"):
        se.delete_element(PID, "s2", confirm=True)
    assert not _wrote(svc)


# ---- edit_slide_table -------------------------------------------------------------------------

def test_insert_rows_goes_above_the_row_it_displaces_or_below_the_last_to_append(svc):
    se.edit_slide_table(PID, "tab", "insert_rows", row=1, count=2)
    assert _requests(svc) == [{"insertTableRows": {
        "tableObjectId": "tab", "cellLocation": {"rowIndex": 1, "columnIndex": 0}, "insertBelow": False, "number": 2}}]
    se.edit_slide_table(PID, "tab", "insert_columns", column=3)
    assert _requests(svc) == [{"insertTableColumns": {
        "tableObjectId": "tab", "cellLocation": {"rowIndex": 0, "columnIndex": 2}, "insertBelow": True, "number": 1}}]


def test_insert_validates_index_and_count(svc):
    with pytest.raises(RuntimeError, match="out of range"):
        se.edit_slide_table(PID, "tab", "insert_rows", row=4)
    with pytest.raises(RuntimeError, match="between 1 and 20"):
        se.edit_slide_table(PID, "tab", "insert_rows", row=0, count=21)
    assert not _wrote(svc)


def test_deleting_rows_with_text_gates_then_deletes_the_same_index_once_per_row(svc):
    gate = se.edit_slide_table(PID, "tab", "delete_rows", row=1, count=2)
    assert gate["status"] == "confirmation_required" and gate["impact"]["deletes_text"] == "10\nSam"
    assert not _wrote(svc)
    se.edit_slide_table(PID, "tab", "delete_rows", row=1, count=2, confirm=True)
    one = {"deleteTableRow": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 1, "columnIndex": 0}}}
    assert _requests(svc) == [one, one]


def test_deleting_an_empty_row_or_column_needs_no_confirm(svc):
    out = se.edit_slide_table(PID, "tab", "delete_rows", row=2)
    assert out["updated"] is True
    assert _requests(svc) == [{"deleteTableRow": {"tableObjectId": "tab", "cellLocation": {"rowIndex": 2, "columnIndex": 0}}}]


def test_delete_refuses_merged_cells_and_deleting_the_whole_table(svc):
    with pytest.raises(RuntimeError, match="merged cell at row 0, column 0"):
        se.edit_slide_table(PID, "mtab", "delete_rows", row=1, confirm=True)
    with pytest.raises(RuntimeError, match="delete_element"):
        se.edit_slide_table(PID, "tab", "delete_columns", column=0, count=3, confirm=True)
    se.edit_slide_table(PID, "mtab", "delete_rows", row=2, confirm=True)  # below the merge is fine
    assert len(_requests(svc)) == 1


def test_merge_gates_when_it_would_join_text_and_sends_the_block(svc):
    gate = se.edit_slide_table(PID, "tab", "merge_cells", row=0, column=0, column_span=2)
    assert gate["status"] == "confirmation_required" and gate["impact"]["joins_text"] == "Q3\nQ4"
    se.edit_slide_table(PID, "tab", "merge_cells", row=0, column=0, column_span=2, confirm=True)
    assert _requests(svc) == [{"mergeTableCells": {"objectId": "tab", "tableRange": {
        "location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 1, "columnSpan": 2}}}]


def test_merging_cells_with_at_most_one_text_needs_no_confirm(svc):
    assert se.edit_slide_table(PID, "tab", "merge_cells", row=1, column=1, row_span=2)["updated"] is True


def test_unmerge_defaults_to_the_merged_cells_own_span(svc):
    se.edit_slide_table(PID, "mtab", "unmerge_cells", row=0, column=0)
    assert _requests(svc) == [{"unmergeTableCells": {"objectId": "mtab", "tableRange": {
        "location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 2, "columnSpan": 1}}}]
    with pytest.raises(RuntimeError, match="not merged"):
        se.edit_slide_table(PID, "mtab", "unmerge_cells", row=0, column=1)


def test_set_column_width_targets_one_column_or_all_and_enforces_the_minimum(svc):
    out = se.edit_slide_table(PID, "tab", "set_column_width", column=2, width=150)
    assert out["before"] == 120
    assert _requests(svc) == [{"updateTableColumnProperties": {
        "objectId": "tab", "tableColumnProperties": {"columnWidth": {"magnitude": 150, "unit": "PT"}},
        "fields": "columnWidth", "columnIndices": [2]}}]
    se.edit_slide_table(PID, "tab", "set_column_width", width=40)
    assert "columnIndices" not in _requests(svc)[0]["updateTableColumnProperties"]
    with pytest.raises(RuntimeError, match="at least 32"):
        se.edit_slide_table(PID, "tab", "set_column_width", width=20)


def test_edit_slide_table_rejects_unknown_actions_stray_arguments_and_non_tables(svc):
    with pytest.raises(RuntimeError, match="unknown action"):
        se.edit_slide_table(PID, "tab", "add_rows", row=0)
    with pytest.raises(RuntimeError, match="does not take width"):
        se.edit_slide_table(PID, "tab", "insert_rows", row=0, width=50)
    with pytest.raises(RuntimeError, match="not a table"):
        se.edit_slide_table(PID, "title", "insert_rows", row=0)
    assert not _wrote(svc)


# ---- format_slide_element ---------------------------------------------------------------------

def test_formatting_a_shape_styles_all_its_text_with_an_exact_field_mask(svc):
    out = se.format_slide_element(PID, "title", bold=True, font_size=18, color="#ff0000", font_family="Roboto")
    assert out["applies"] == {"bold": True, "font_family": "Roboto", "font_size": 18, "color": "#ff0000"}
    assert _requests(svc) == [{"updateTextStyle": {
        "objectId": "title",
        "textRange": {"type": "ALL"},
        "style": {
            "bold": True,
            "fontFamily": "Roboto",
            "fontSize": {"magnitude": 18, "unit": "PT"},
            "foregroundColor": {"opaqueColor": {"rgbColor": {"red": 1.0, "green": 0.0, "blue": 0.0}}},
        },
        "fields": "bold,fontFamily,fontSize,foregroundColor",
    }}]


def test_match_styles_each_occurrence_at_utf16_indexes(svc):
    out = se.format_slide_element(PID, "box", match="Revenue", italic=True)
    assert out["occurrences"] == 2
    # "Revenue up 😀 " is 13 code points but 14 UTF-16 code units: the emoji is a surrogate pair.
    ranges = [r["updateTextStyle"]["textRange"] for r in _requests(svc)]
    assert ranges == [
        {"type": "FIXED_RANGE", "startIndex": 0, "endIndex": 7},
        {"type": "FIXED_RANGE", "startIndex": 14, "endIndex": 21},
    ]


def test_alignment_and_fill_send_paragraph_and_shape_updates(svc):
    se.format_slide_element(PID, "title", alignment="center", fill_color="#00ff00")
    assert _requests(svc) == [
        {"updateShapeProperties": {
            "objectId": "title",
            "shapeProperties": {"shapeBackgroundFill": {"solidFill": {"color": {"rgbColor": {"red": 0.0, "green": 1.0, "blue": 0.0}}}}},
            "fields": "shapeBackgroundFill.solidFill.color",
        }},
        {"updateParagraphStyle": {
            "objectId": "title", "textRange": {"type": "ALL"}, "style": {"alignment": "CENTER"}, "fields": "alignment",
        }},
    ]


def test_a_table_row_is_styled_cell_by_cell_and_filled_as_one_range(svc):
    out = se.format_slide_element(PID, "tab", row=0, bold=True, fill_color="#000000")
    assert out["cells"] == 3
    fill, *styles = _requests(svc)
    assert fill["updateTableCellProperties"]["tableRange"] == {
        "location": {"rowIndex": 0, "columnIndex": 0}, "rowSpan": 1, "columnSpan": 3}
    assert [s["updateTextStyle"]["cellLocation"] for s in styles] == [
        {"rowIndex": 0, "columnIndex": c} for c in range(3)]


def test_empty_cells_are_skipped_for_text_but_still_filled(svc):
    out = se.format_slide_element(PID, "tab", column=1, bold=True, fill_color="#ffffff")
    assert out["skipped_empty"] == 2  # Q4 has text; the two cells below it do not
    kinds = [next(iter(r)) for r in _requests(svc)]
    assert kinds == ["updateTableCellProperties", "updateTextStyle"]


def test_format_refuses_nothing_to_do(svc):
    with pytest.raises(RuntimeError, match="nothing to format"):
        se.format_slide_element(PID, "title")
    with pytest.raises(RuntimeError, match="no text to style"):
        se.format_slide_element(PID, "empty", bold=True)
    with pytest.raises(RuntimeError, match="no match"):
        se.format_slide_element(PID, "title", match="roadmap", bold=True)
    with pytest.raises(RuntimeError, match="only shapes"):
        se.format_slide_element(PID, "pic", bold=True)
    with pytest.raises(RuntimeError, match="hex"):
        se.format_slide_element(PID, "title", color="red")
    with pytest.raises(RuntimeError, match="fill_color always covers"):
        se.format_slide_element(PID, "title", match="Road", fill_color="#000000")
    assert not _wrote(svc)


def test_format_dry_run_does_not_write(svc):
    assert se.format_slide_element(PID, "title", bold=True, dry_run=True)["dry_run"] is True
    assert not _wrote(svc)


# ---- insert_image -----------------------------------------------------------------------------

def test_adding_an_image_needs_no_confirm_and_sends_the_url_and_box(svc):
    out = se.insert_image(PID, "https://example.com/a.png", slide="1", x=1, y=2, width=30, height=40)
    assert out["object_id"] == "gmcp_new"
    (req,) = _requests(svc)
    assert req["createImage"]["url"] == "https://example.com/a.png"
    assert req["createImage"]["elementProperties"]["size"]["width"] == {"magnitude": 30, "unit": "PT"}


def test_replacing_an_image_gates_then_keeps_its_frame(svc):
    gate = se.insert_image(PID, "https://example.com/b.png", replace="pic")
    assert gate["status"] == "confirmation_required"
    assert not _wrote(svc)
    se.insert_image(PID, "https://example.com/b.png", replace="pic", confirm=True)
    assert _requests(svc) == [{"replaceImage": {
        "imageObjectId": "pic", "url": "https://example.com/b.png", "imageReplaceMethod": "CENTER_INSIDE"}}]


def test_insert_image_validates_the_target_and_url(svc):
    with pytest.raises(RuntimeError, match="exactly one"):
        se.insert_image(PID, "https://example.com/a.png")
    with pytest.raises(RuntimeError, match="exactly one"):
        se.insert_image(PID, "https://example.com/a.png", slide="1", replace="pic")
    with pytest.raises(RuntimeError, match="not an image"):
        se.insert_image(PID, "https://example.com/a.png", replace="title", confirm=True)
    with pytest.raises(RuntimeError, match="apply only when adding"):
        se.insert_image(PID, "https://example.com/a.png", replace="pic", x=1, y=1, confirm=True)
    with pytest.raises(RuntimeError, match="http"):
        se.insert_image(PID, "file:///etc/passwd", slide="1")
    with pytest.raises(RuntimeError, match="2048-byte"):
        se.insert_image(PID, "https://example.com/" + "a" * 2100, slide="1")
    assert not _wrote(svc)


# ---- insert_sheets_chart ----------------------------------------------------------------------

def test_a_lone_chart_is_picked_and_inserted_linked(svc, charts):
    charts((42, "Revenue"))
    out = se.insert_sheets_chart(PID, SID, slide="2", x=0, y=0, width=300, height=200)
    assert out["chart_id"] == 42 and out["chart_title"] == "Revenue"
    (req,) = _requests(svc)
    assert req["createSheetsChart"]["spreadsheetId"] == SID
    assert req["createSheetsChart"]["chartId"] == 42
    assert req["createSheetsChart"]["linkingMode"] == "LINKED"
    assert req["createSheetsChart"]["elementProperties"]["pageObjectId"] == "s2"


def test_several_charts_without_chart_id_are_listed_instead_of_guessed(svc, charts):
    charts((1, "Revenue"), (2, ""))
    with pytest.raises(RuntimeError, match=r"has 2 charts: 1 \(Revenue, tab Data\); 2 \(untitled, tab Data\)"):
        se.insert_sheets_chart(PID, SID, slide="1")
    with pytest.raises(RuntimeError, match="no chart 7"):
        se.insert_sheets_chart(PID, SID, slide="1", chart_id=7)
    assert not _wrote(svc)


def test_replacing_with_a_chart_gates_then_takes_the_frame_and_deletes_the_old_element(svc, charts):
    charts((5, "Pipeline"))
    gate = se.insert_sheets_chart(PID, SID, replace="pic", linked=False)
    assert gate["status"] == "confirmation_required" and gate["impact"]["replaces_kind"] == "image"
    assert not _wrote(svc)
    se.insert_sheets_chart(PID, SID, replace="pic", linked=False, confirm=True)
    create, delete = _requests(svc)
    pic = _deck()["slides"][0]["pageElements"][4]
    assert create["createSheetsChart"]["linkingMode"] == "NOT_LINKED_IMAGE"
    assert create["createSheetsChart"]["elementProperties"] == {
        "pageObjectId": "s1", "size": pic["size"], "transform": pic["transform"]}
    assert delete == {"deleteObject": {"objectId": "pic"}}
