import tempfile
import unittest
from datetime import date
from pathlib import Path
from unittest.mock import patch

import progress
import progress_history


class ProgressSourceTests(unittest.TestCase):
    def test_source_url_uses_the_measured_branch(self):
        with patch.dict(progress.os.environ, {"X2X_PROGRESS_REF": "agent/complete-project"}):
            self.assertEqual(
                progress.source_url(),
                "https://github.com/torvaldsdev/xbox2xbox/blob/agent/complete-project",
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
        self.assertIn("queue.missing#11", measured["groups"][0]["todo_names"])
        self.assertEqual((result["done"], result["total"]), (1, 2))
        self.assertEqual(result["groups"][0]["todo_names"], ["queue.slot#11"])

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
    def test_widget_lists_each_title_at_zero(self):
        body, height = progress.game_progress(1000, 0)
        svg = "\n".join(body)
        for name, _ in progress.GAMES:
            self.assertIn(name, svg)
        self.assertEqual(svg.count(">0%</text>"), len(progress.GAMES))
        self.assertGreater(height, 0)


if __name__ == "__main__":
    unittest.main()
