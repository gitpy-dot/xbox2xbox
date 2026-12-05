import json
import tempfile
import unittest
from datetime import date
from pathlib import Path
from unittest.mock import patch

import progress
import progress_history


class ProgressSourceTests(unittest.TestCase):
    def test_source_url_uses_the_measured_branch(self):
        with patch.dict(progress.os.environ, {
            "GITHUB_REPOSITORY": "example-owner/example-repo",
            "X2X_PROGRESS_REF": "agent/complete-project",
        }):
            self.assertEqual(
                progress.source_url(),
                "https://github.com/example-owner/example-repo/blob/agent/complete-project",
            )


class WeeklyProgressTests(unittest.TestCase):
    def test_change_expires_after_seven_utc_days_without_a_commit(self):
        points = [{"date": "2026-11-25", "exports": {"done": 0}},
                  {"date": "2026-12-01", "exports": {"done": 149}}]
        self.assertEqual(progress_history.gained(points, 7, date(2026, 12, 7)), 149)
        self.assertEqual(progress_history.gained(points, 7, date(2026, 12, 8)), 0)


class GpuProgressTests(unittest.TestCase):
    def test_declaration_block_skips_const_generic_braces(self):
        source = progress.mask(
            """
            static FUNCTIONS: Table<36> = {
                let mut functions = object::d3d12_object(
                    object::missing_table::<{ ObjectKind::Queue.index() }, 36>()
                );
                functions[10] = execute as *const ();
                functions
            };
            static AFTER: Table<1> = { functions[11] = unrelated as *const () };
            """
        )
        builder = progress.VTABLE.search(source)
        self.assertIsNotNone(builder)
        block = progress.declaration_block(source, builder.start())
        self.assertIn("functions[10] = execute", block)
        self.assertNotIn("functions[11]", block)

    def test_generated_table_counts_method_array_and_leaves_missing_slot_todo(self):
        source = """
        extern "system" fn execute() { std::hint::black_box(()); }
        extern "system" fn missing() { object::missing(); }
        const METHODS: [(usize, *const ()); 2] = [
            (10, execute as *const ()),
            (11, missing as *const ()),
        ];
        pub const fn queue_table() -> [*const (); 36] {
            let mut functions = object::d3d12_object(
                object::missing_table::<{ object::ObjectKind::Queue.index() }, 36>()
            );
            let mut index = 0;
            while index < METHODS.len() {
                let (slot, method) = METHODS[index];
                functions[slot] = method;
                index += 1;
            }
            functions
        }
        """
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "console_queue.rs").write_text(source, encoding="utf-8")
            with patch.object(progress, "GPU", root):
                measured = progress.collect_gpu()
            surface = {"queue": ["queue.execute#10", "queue.slot#11"]}
            result = progress.against_surface(measured, surface)
        self.assertEqual(measured["total"], 36)
        self.assertIn("queue.execute#10", measured["groups"][0]["done_names"])
        self.assertIn("queue.missing#11", measured["groups"][0]["partial_names"])
        self.assertEqual((result["done"], result["partial"], result["total"]), (1, 1, 2))
        self.assertEqual(result["groups"][0]["partial_names"], ["queue.slot#11"])
        self.assertEqual(result["groups"][0]["todo_names"], [])

    def test_direct_assignments_accept_short_names_and_unqualified_kinds(self):
        source = """
        static F: Table<8> = {
            let mut f = object::missing_table::<{ Fence.index() }, 8>();
            f[0] = query as *const ();
            f[7] = parent as *const ();
            f
        };
        extern "system" fn query() { std::hint::black_box(()); }
        extern "system" fn parent() { std::hint::black_box(()); }
        """
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "console_fence.rs").write_text(source, encoding="utf-8")
            with patch.object(progress, "GPU", root):
                measured = progress.collect_gpu()
        names = measured["groups"][0]["done_names"]
        self.assertIn("fence.query#0", names)
        self.assertIn("fence.parent#7", names)
        self.assertEqual(measured["done"], 4)

    def test_host_and_console_modules_merge_for_the_same_surface_group(self):
        console = """
        static F: Table<4> = {
            let mut f = object::missing_table::<{ Fence.index() }, 4>();
            f[0] = query as *const ();
            f
        };
        extern "system" fn query() { std::hint::black_box(()); }
        """
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "console_fence.rs").write_text(console, encoding="utf-8")
            (root / "fence.rs").write_text("// host fence has no console vtable\n", encoding="utf-8")
            with patch.object(progress, "GPU", root):
                measured = progress.collect_gpu()
        self.assertEqual(len(measured["groups"]), 1)
        self.assertEqual(measured["groups"][0]["name"], "fence")
        self.assertIn("fence.query#0", measured["groups"][0]["done_names"])


    def test_object_kind_labels_merge_console_modules_into_surface_groups(self):
        source = """
        static F: Table<12> = {
            let mut f = object::missing_table::<{ object::ObjectKind::DescriptorHeap.index() }, 12>();
            f[0] = query as *const ();
            f[8] = get_desc as *const ();
            f
        };
        extern "system" fn query() { std::hint::black_box(()); }
        extern "system" fn get_desc() { std::hint::black_box(()); }
        """
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "console_descriptor.rs").write_text(source, encoding="utf-8")
            with patch.object(progress, "GPU", root):
                measured = progress.collect_gpu()
        self.assertEqual(measured["groups"][0]["name"], "descriptor")
        names = measured["groups"][0]["done_names"]
        self.assertIn("descriptor_heap.query#0", names)
        self.assertIn("descriptor_heap.get_desc#8", names)
        self.assertIn("descriptor_heap.slot#11", measured["groups"][0]["todo_names"])


class GameProgressTests(unittest.TestCase):
    def test_widget_shows_each_title_with_its_checklist_percentage(self):
        games = [("A", [("closed", "crate/src/a.rs#L1"), ("open", None)], True),
                 ("B", [("open", None)], False)]
        body, height = progress.game_progress(1000, 0, 0, progress.title_bars(games))
        svg = "\n".join(body)
        for name in ("A", "B"):
            self.assertIn(name, svg)
        self.assertIn(">50%</text>", svg)
        self.assertIn(">0%</text>", svg)
        self.assertGreater(height, 0)

    def test_gta_vi_opens_its_package_drive_through_a_linked_test(self):
        games = {name: (tasks, accepted) for name, tasks, accepted in progress.title_tasks(progress.ROOT)}
        tasks, accepted = games["GTA VI"]
        self.assertEqual((sum(evidence is not None for _, evidence in tasks), len(tasks), accepted),
                         (1, 10, False))


class PartialStateTests(unittest.TestCase):
    def group(self):
        return {"name": "m", "label": "m", "done": 1, "partial": 2, "todo": 3,
                "done_names": ["a"], "partial_names": ["b", "c"], "todo_names": ["d", "e", "f"]}

    def test_summary_keeps_stubs_out_of_implemented_but_in_the_total(self):
        data = progress.summarize([self.group()])
        self.assertEqual((data["done"], data["partial"], data["total"], data["percent"]), (1, 2, 6, 16.67))
        progress.validate_metric(data, "synthetic")

    def test_tiles_colour_stubs_amber_and_the_legend_names_each_state(self):
        body = "\n".join(progress.tile(self.group(), 0, 0, 100, 100))
        self.assertIn(progress.PARTIAL_COLOR, body)
        self.assertIn("2 stub", body)
        key = "\n".join(progress.legend({"groups": [self.group()]}, 0, 12))
        for label in ("implemented", "stub", "not implemented"):
            self.assertIn(label, key)

    def test_a_surface_entry_with_only_a_stub_body_counts_as_partial(self):
        measured = progress.summarize([{"name": "m", "label": "m", "done": 0, "partial": 1, "todo": 0,
                                        "done_names": [], "partial_names": ["stubbed"], "todo_names": []}])
        result = progress.against_surface(measured, {"m": ["stubbed", "absent"]})
        group = result["groups"][0]
        self.assertEqual((group["done"], group["partial"], group["todo"]), (0, 1, 1))
        self.assertEqual(group["partial_names"], ["stubbed"])
        self.assertEqual(group["todo_names"], ["absent"])


class BadgeMetricTests(unittest.TestCase):
    def test_parity_badge_counts_only_evidenced_tasks(self):
        subsystems = [("A", [("first", "crate/src/a.rs"), ("second", None)], ()),
                      ("B", [("third", "crate/src/b.rs")], ())]
        self.assertEqual(progress.parity_metric(subsystems), {"done": 2, "total": 3, "percent": 66.67})

    def test_titles_badge_counts_titles_with_an_accepted_run(self):
        self.assertEqual(progress.titles_metric([("A", [], False), ("B", [("x", "y")], True)]),
                         {"done": 1, "total": 2, "percent": 50.0})


class ConsoleProgressTests(unittest.TestCase):
    def write(self, folder, name, payload):
        path = Path(folder) / name
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    def test_collect_console_counts_each_console_only_name_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = self.write(tmp, "console.json", {
                "Alpha.dll": {"exports": [["A", 0, None, []], ["B", 0, None, []],
                                          ["A", 0, None, []], ["Pc", 1, None, []]]},
                "Beta.dll": {"exports": [["C", 0, None, []]]},
            })
            data = progress.collect_console({"A"}, {"B"}, source)
        self.assertEqual((data["done"], data["partial"], data["total"]), (1, 1, 3))
        groups = {group["name"]: group for group in data["groups"]}
        self.assertEqual(groups["alpha.dll"]["done_names"], ["A"])
        self.assertEqual(groups["alpha.dll"]["partial_names"], ["B"])
        self.assertEqual(groups["beta.dll"]["todo_names"], ["C"])
        progress.validate_metric(data, "console")

    def test_title_usage_resolves_api_set_hosts_and_dynamic_imports(self):
        with tempfile.TemporaryDirectory() as tmp:
            console = self.write(tmp, "console.json", {
                "AcpHal.dll": {"exports": [["ApuAlloc", 0, None, []]]},
                "KernelBase.dll": {"exports": [["AcpHalCreate", 0, None, []]]},
            })
            titles = self.write(tmp, "titles.json", {"T": {
                "binaries": {"a.exe": [
                    {"module": "AcpHal.dll", "functions": ["ApuAlloc"], "hosts": [None], "names": [None]},
                    {"module": "api-ms-win-core-x.dll", "functions": ["AcpHalCreate"],
                     "hosts": [None], "names": [None]},
                ]},
                "dynamic": {"x.dll": {"Other.dll": ["Dyn"]}},
            }})
            used, names = progress.console_title_usage(
                json.loads(console.read_text(encoding="utf-8")), titles)
        self.assertIn(("acphal.dll", "ApuAlloc"), used)
        self.assertIn(("kernelbase.dll", "AcpHalCreate"), used)
        self.assertIn(("other.dll", "Dyn"), used)
        self.assertEqual(names, ["T"])

    def test_console_tiles_lighten_imported_names_and_keep_states(self):
        group = {"name": "alpha.dll", "label": "Alpha.dll", "done": 1, "partial": 1, "todo": 1,
                 "done_names": ["A"], "partial_names": ["B"], "todo_names": ["C"]}
        data = progress.summarize([group])
        parts, height = progress.console_map("Console", data, {("alpha.dll", "B")}, 0)
        svg = "\n".join(parts)
        self.assertIn("33.33% (1/3)", svg)
        self.assertIn(progress.lighten(progress.PARTIAL_COLOR), svg)
        self.assertIn("lighter = imported by an analysed title", svg)
        self.assertGreater(height, progress.HEADER)


if __name__ == "__main__":
    unittest.main()
