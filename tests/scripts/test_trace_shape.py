#!/usr/bin/env python3
"""Tests of trace-shape.py, on traces made from a flow file of this repository."""

import contextlib
import copy
import importlib.util
import io
import json
import pathlib
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("trace_shape", HERE / "trace-shape.py")
trace_shape = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(trace_shape)

FLOW = trace_shape.FLOWS / "estimate.json"
CANARY = "canary-tenant-value"


def records():
    """The flow as trace files would hold it, with a canary in its text."""
    flow = json.loads(FLOW.read_text(encoding="utf-8"))
    made = []
    for entry in flow["exchanges"]:
        body = entry.get("body")
        body = copy.deepcopy(flow["bodies"][body] if isinstance(body, str) else body)
        if isinstance(body, dict) and "displayName" in body:
            body["displayName"] = CANARY
        made.append(
            {
                "request": {
                    "method": entry["method"],
                    "url": entry["url"],
                    "body": entry.get("request"),
                },
                "response": {
                    "status": entry["status"],
                    "headers": entry.get("headers", {}),
                    "body": body,
                },
            }
        )
    return made


class TraceShape(unittest.TestCase):
    def run_on(self, made, *options):
        with tempfile.TemporaryDirectory() as folder:
            for number, record in enumerate(made):
                path = pathlib.Path(folder) / f"{number:03}.json"
                path.write_text(json.dumps(record), encoding="utf-8")
            others = [
                [1],
                {"request": {"method": "GET", "url": 7}, "response": {"status": 200}},
                {"request": {"method": [], "url": "x"}, "response": {"status": {}}},
                {
                    "request": {"method": "GET", "url": "https:" + "//[x]/"},
                    "response": {"status": 200},
                },
            ]
            for number, other in enumerate(others):
                path = pathlib.Path(folder) / f"other-{number}.json"
                path.write_text(json.dumps(other), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
                code = trace_shape.main([folder, "--flow", str(FLOW), *options])
        self.assertNotIn(CANARY, out.getvalue())
        return code, out.getvalue()

    def search(self, made):
        return [r for r in made if "contentQuery" in (r["response"]["body"] or {})]

    def test_a_flow_with_the_shape_of_its_traces_is_the_same(self):
        code, out = self.run_on(records())
        self.assertEqual(code, 0, out)
        self.assertNotIn("differs", out)
        self.assertNotIn("noted", out)
        self.assertNotIn("untraced", out)

    def test_a_key_graph_sends_and_the_flow_lacks_is_a_difference(self):
        made = records()
        for record in self.search(made):
            record["response"]["body"]["newKey"] = CANARY
        code, out = self.run_on(made, "--show-keys")
        self.assertEqual(code, 1)
        self.assertIn("answer.newKey: in every trace, not in the flow", out)

    def test_a_key_only_the_flow_has_is_a_difference(self):
        made = records()
        for record in self.search(made):
            del record["response"]["body"]["dataSourceScopes"]
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn("answer.dataSourceScopes: only in the flow", out)

    def test_another_type_is_a_difference(self):
        made = records()
        for record in self.search(made):
            record["response"]["body"]["contentQuery"] = 7
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn("answer.contentQuery: string in the flow, number in traces", out)

    def test_a_request_body_and_a_header_are_compared(self):
        made = records()
        post = next(r for r in made if r["request"]["method"] == "POST")
        post["request"]["body"] = {}
        post["response"]["headers"] = {}
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn("request.statisticsOptions: only in the flow", out)
        self.assertIn("header location: only in the flow", out)

    def test_a_key_no_public_fixture_has_is_not_shown_unless_asked_for(self):
        made = records()
        for record in self.search(made):
            record["response"]["body"]["kimwest"] = {"kim@contoso.example": 1}
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn("answer.{key}: in every trace, not in the flow", out)
        self.assertNotIn("kim", out)
        _, out = self.run_on(made, "--show-keys")
        self.assertIn("answer.kimwest: in every trace, not in the flow", out)

    def finished(self, made):
        for record in made:
            body = record["response"]["body"] or {}
            if body.get("status") == "succeeded":
                return body
        raise AssertionError("no finished operation")

    def test_a_list_empty_on_one_side_is_noted(self):
        made = records()
        self.finished(made)["reportFileMetadata"] = []
        code, out = self.run_on(made)
        self.assertEqual(code, 0)
        self.assertIn(
            "note: answer.reportFileMetadata[]: a kind of record only in the flow", out
        )
        made = records()
        for record in made:
            if record["request"]["url"].endswith("/operations"):
                record["response"]["body"]["value"] = [{"id": CANARY}]
        code, out = self.run_on(made)
        self.assertEqual(code, 0)
        self.assertIn("note: answer.value[]: a kind of record only in traces", out)

    def test_a_list_that_is_null_in_traces_is_a_type_difference_alone(self):
        made = records()
        self.finished(made)["reportFileMetadata"] = None
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn(
            "answer.reportFileMetadata: list in the flow, null in traces", out
        )
        self.assertNotIn("reportFileMetadata[]", out)

    def test_a_type_only_some_traces_have_is_noted(self):
        made = records()
        files = self.finished(made)["reportFileMetadata"]
        files.append({**files[0], "downloadUrl": None})
        code, out = self.run_on(made)
        self.assertEqual(code, 0)
        self.assertIn(
            "note: answer.reportFileMetadata[].downloadUrl: also null in traces", out
        )

    def test_a_record_key_every_trace_has_is_a_difference(self):
        made = records()
        self.finished(made)["reportFileMetadata"][0]["resultInfo"] = CANARY
        code, out = self.run_on(made)
        self.assertEqual(code, 1)
        self.assertIn(
            "answer.reportFileMetadata[].resultInfo: in every trace, not in the flow", out
        )

    def test_an_empty_list_in_one_trace_does_not_hide_a_key_of_the_others(self):
        made = records()
        empty = copy.deepcopy(made)
        self.finished(empty)["reportFileMetadata"] = []
        self.finished(made)["reportFileMetadata"][0]["resultInfo"] = CANARY
        code, out = self.run_on(made + empty)
        self.assertEqual(code, 1)
        self.assertIn(
            "answer.reportFileMetadata[].resultInfo: in every trace, not in the flow", out
        )

    def test_a_key_only_some_traces_have_is_noted(self):
        made, without = records(), records()
        del self.finished(without)["percentProgress"]
        code, out = self.run_on(made + without)
        self.assertEqual(code, 0)
        self.assertIn(
            "note: answer.percentProgress: missing from some traces", out
        )

    def test_a_key_only_some_records_of_a_list_have_is_noted(self):
        made = records()
        files = self.finished(made)["reportFileMetadata"]
        files.append({**files[0], "resultInfo": None})
        code, out = self.run_on(made)
        self.assertEqual(code, 0)
        self.assertIn(
            "note: answer.reportFileMetadata[].resultInfo: "
            "in some traces, not in the flow",
            out,
        )

    def compared(self, flow, traced):
        shapes = [
            trace_shape.exchange_shape(None, {}, {"value": records}, True)
            for records in (flow, traced)
        ]
        return trace_shape.compare(*shapes, None)

    def test_a_key_optional_on_both_sides_is_noted(self):
        both = [{"id": "1", "a": 1, "b": 1}, {"id": "2"}]
        differences, notes = self.compared(both, [{"id": "1", "a": 1}, {"id": "2", "b": 1}])
        self.assertEqual(differences, set())
        self.assertIn("answer.value[].a: missing from some traces", notes)

    def test_records_of_different_kinds_are_not_merged(self):
        def pair(estimate, export):
            return [
                {"action": "estimateStatistics", "files": estimate},
                {"action": "exportResult", "files": export},
            ]

        differences, _ = self.compared(pair([], None), pair(None, []))
        self.assertEqual(
            differences,
            {
                "answer.value[].files: list in the flow, null in traces",
                "answer.value[].files: null in the flow, list in traces",
            },
        )

    def test_downloads_are_told_apart_by_the_name_listed_for_their_url(self):
        host = "https://alpha.example"
        names = {"a": "Reports-x.zip", "b": "Items.1.001.x.zip", "c": f"{CANARY}.zip"}
        files = [{"fileName": n, "downloadUrl": f"{host}/{u}"} for u, n in names.items()]
        report = [{"fileName": "Reports-y.zip", "downloadUrl": f"{host}/e"}]
        kinds = trace_shape.file_kinds(
            [
                None,
                {"action": "exportResult", "exportFileMetadata": files},
                {"action": "estimateStatistics", "reportFileMetadata": report},
            ]
        )
        routes = [trace_shape.route(f"{host}/{u}", kinds) for u in "abcde"]
        self.assertEqual(
            routes,
            [
                "download exportResult Reports",
                "download exportResult Items",
                "download exportResult {other}",
                "download {other}",
                "download estimateStatistics Reports",
            ],
        )

    def test_an_exchange_no_trace_has_is_untraced_and_not_a_failure(self):
        made = [r for r in records() if r["request"]["method"] == "GET"]
        code, out = self.run_on(made)
        self.assertEqual(code, 0, out)
        self.assertEqual(out.count("untraced"), 1)

    def test_an_id_or_address_in_a_route_is_not_shown(self):
        url = f"https://graph.microsoft.com/v1.0/users/{CANARY}/mySite?$filter={CANARY}"
        self.assertEqual(trace_shape.route(url, {}), "/v1.0/users/{id}/mySite")

    def test_no_traces_exits_2(self):
        code, _ = self.run_on([])
        self.assertEqual(code, 2)


if __name__ == "__main__":
    unittest.main()
