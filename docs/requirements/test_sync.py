"""Проверки на временной копии Eidolon. Рабочие документы не изменяются."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class SyncTest(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.directory = Path(workspace.name)
        self.eidolon = self.directory / "eidolon/docs"
        root = self.eidolon

        root.mkdir(parents=True)
        (root.parent / ".git").mkdir()
        (root / "exchange").mkdir()
        (root / "exchange/README.md").write_text("# Обмен\n", encoding="utf-8")
        for area, owner in (("project", "EID"), ("infrastructure", "INFRA"), ("integration", "INT")):
            folder = root / "requirements" / area
            folder.mkdir(parents=True)
            (folder / "README.md").write_text(f"### REQUIREMENT-{owner}-CHECK-01\n", encoding="utf-8")
        shutil.copyfile(Path(__file__).with_name("sync.py"), root / "requirements/sync.py")
        self.run_sync(self.eidolon, "--sync")

    def snapshot(self):
        return {file: file.read_bytes() for file in self.directory.rglob("*") if file.is_file()}

    def run_sync(self, root, option, success=True):
        before = self.snapshot()
        result = subprocess.run(
            [sys.executable, str(root / "requirements/sync.py"), option],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        if not success:
            expected = "Требуется синхронизация" if option == "--check" else "REQ01"
            self.assertIn(expected, result.stderr)
        if option == "--check" or not success:
            self.assertEqual(before, self.snapshot())

    def draft(self, topic="Потеря журнала", request="При отказе записи теряется журнал."):
        template = Path(__file__).parents[1] / "exchange/README.md"
        card = template.read_text(encoding="utf-8").split("```markdown\n")[1].split("```")[0]
        card = card.replace("TASK-EID-0001 — Краткая тема", f"NEW — {topic}")
        return card.replace("Контекст, ожидаемое и фактическое поведение, способ проверки.", request)

    def invoke(self, root, option, draft, *args):
        return subprocess.run(
            [sys.executable, str(root / "requirements/sync.py"), option, *args],
            input=draft,
            text=True,
            capture_output=True,
            timeout=10,
        )

    def review(self, draft):
        before = self.snapshot()
        result = self.invoke(self.eidolon, "--review-task", draft)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(before, self.snapshot())
        return result.stdout.split("review=")[-1].strip()

    def register(self, draft):
        result = self.invoke(self.eidolon, "--create-task", draft, self.review(draft))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.run_sync(self.eidolon, "--check")

    def test_duplicates_and_closed_candidates(self):
        self.register(self.draft())
        task = self.eidolon / "exchange/TASK-EID-0001.md"
        closed = task.read_text(encoding="utf-8").replace("Новая", "Закрыта").replace("не определена", "1.0")
        closed = closed.replace("Ожидается.", "Проверено.").replace("Ожидаются.", "- Проверить.")
        task.write_text(closed, encoding="utf-8")
        self.run_sync(self.eidolon, "--sync")
        before = self.snapshot()
        duplicate = self.invoke(self.eidolon, "--review-task", self.draft("ПОТЕРЯ   ЖУРНАЛА"))
        self.assertNotEqual(duplicate.returncode, 0)
        self.assertIn("TASK-EID-0001", duplicate.stderr)
        self.assertEqual(before, self.snapshot())
        related = self.draft(request="Журнал пропадает при смене папки. См. [задачу](TASK-EID-0001.md).")
        result = self.invoke(self.eidolon, "--review-task", related)
        self.assertIn("TASK-EID-0001", result.stdout)
        self.assertIn("Закрыта", result.stdout)
        self.register(related)
        self.assertTrue((self.eidolon / "exchange/TASK-EID-0002.md").exists())

    def test_invalid_links_and_changed_draft(self):
        token = self.review(self.draft())
        before = self.snapshot()
        for key in ("TASK-EID-0001", "TASK-GL-9999"):
            result = self.invoke(self.eidolon, "--review-task", self.draft(request=f"[См.]({key}.md)"))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(key, result.stderr)
        changed = self.invoke(self.eidolon, "--create-task", self.draft("Другая тема"), token)
        self.assertNotEqual(changed.returncode, 0)
        self.assertEqual(before, self.snapshot())

    def test_stale_review_and_local_author_numbers(self):
        first = self.draft(request="Компонент: Журнал\n\nREQUIREMENT-INT-CHECK-01")
        second = self.draft("Уведомление", "Компонент: журнал\n\nДругой запрос.")
        token = self.review(second)
        self.register(first)
        before = self.snapshot()
        result = self.invoke(self.eidolon, "--create-task", second, token)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--review-task", result.stderr)
        self.assertEqual(before, self.snapshot())
        preview = self.invoke(self.eidolon, "--review-task", second)
        self.assertIn("Компонент: журнал", preview.stdout)
        self.register(second)
        self.assertTrue((self.eidolon / "exchange/TASK-EID-0002.md").exists())

    def test_registration_requires_local_author_and_public_details(self):
        foreign = self.draft().replace("Автор: Eidolon", "Автор: Сервис IG")
        foreign = foreign.replace("Получатель: Сервис IG", "Получатель: Eidolon")
        before = self.snapshot()
        for draft in (foreign, self.draft(request="См. src/private.rs"), self.draft(request="[Файл](%2e%2e/private)")):
            with self.subTest(draft=draft):
                result = self.invoke(self.eidolon, "--review-task", draft)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.snapshot(), before)

    def test_sync_rejects_manual_duplicate_or_ambiguous_number(self):
        self.register(self.draft())
        for key in ("TASK-EID-0002", "TASK-EID-00001"):
            path = self.eidolon / f"exchange/{key}.md"
            path.write_text(self.draft().replace("# NEW", f"# {key}"), encoding="utf-8")
            self.run_sync(self.eidolon, "--sync", False)
            path.unlink()

    def test_concurrent_registration(self):
        draft = self.draft()
        token = self.review(draft)
        processes = []
        for _ in range(2):
            process = subprocess.Popen(
                [sys.executable, str(self.eidolon / "requirements/sync.py"), "--create-task", token],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            processes.append(process)
            process.stdin.write(draft)
            process.stdin.close()
        for process in processes:
            process.wait(timeout=10)
            process.stdout.close()
            process.stderr.close()
        self.assertEqual(sorted(process.returncode for process in processes), [0, 1])
        self.assertEqual(len(list((self.eidolon / "exchange").glob("TASK-*.md"))), 1)
        self.run_sync(self.eidolon, "--check")

    def test_isolation(self):
        neighbor = self.directory / "other/docs"
        neighbor.mkdir(parents=True)
        sentinel = neighbor / "README.md"
        sentinel.write_bytes(b"untouched")
        for area in ("integration", "infrastructure"):
            (self.eidolon / f"requirements/{area}/next.md").write_text("Дополнение", encoding="utf-8")
        local = self.eidolon / "requirements/project/rules.md"
        local.write_text("### REQUIREMENT-EID-UI-02\n", encoding="utf-8")
        self.run_sync(self.eidolon, "--check", False)
        self.run_sync(self.eidolon, "--sync")
        self.run_sync(self.eidolon, "--check")
        self.assertEqual(list(neighbor.iterdir()), [sentinel])
        self.assertEqual(sentinel.read_bytes(), b"untouched")
        self.assertEqual(local.read_text(encoding="utf-8"), "### REQUIREMENT-EID-UI-02\n")

    def test_missing_file(self):
        (self.eidolon / "exchange/README.md").unlink()
        self.run_sync(self.eidolon, "--sync", False)

    def test_duplicate_and_wrong_owner(self):
        for owner in ("EID", "GL", "INFRA"):
            with self.subTest(owner=owner):
                extra = self.eidolon / "requirements/project/extra.md"
                extra.write_text(f"### REQUIREMENT-{owner}-CHECK-01\n", encoding="utf-8")
                self.run_sync(self.eidolon, "--sync", False)

    def test_exchange(self):
        template = Path(__file__).parents[1] / "exchange/README.md"
        card = template.read_text(encoding="utf-8").split("\x60\x60\x60markdown\n")[1].split("\x60\x60\x60")[0]
        task = "exchange/TASK-EID-0001.md"
        (self.eidolon / task).write_text(card, encoding="utf-8")
        self.run_sync(self.eidolon, "--sync")
        self.assertIn("TASK-EID-0001", (self.eidolon / "exchange/INDEX.md").read_text(encoding="utf-8"))
        closed = card.replace("Новая", "Закрыта").replace("не определена", "1.0.0")
        (self.eidolon / task).write_text(closed, encoding="utf-8")
        self.run_sync(self.eidolon, "--sync", False)
        reply = card.replace("Новая", "На проверке").replace("Ожидается.", "Исправлено в 1.0.0.", 1)
        reply = reply.replace("Ожидаются.", "- Сверить версию.")
        (self.eidolon / task).write_text(reply, encoding="utf-8")
        self.run_sync(self.eidolon, "--sync")
        self.assertEqual((self.eidolon / task).read_text(encoding="utf-8"), reply)
        wrong_recipient = reply.replace("Получатель: Сервис IG", "Получатель: Eidolon")
        (self.eidolon / task).write_text(wrong_recipient, encoding="utf-8")
        self.run_sync(self.eidolon, "--sync", False)

    def test_manual_index_and_symlink(self):
        original = (self.eidolon / "exchange/INDEX.md").read_bytes()
        (self.eidolon / "exchange/INDEX.md").write_text("Правка вручную", encoding="utf-8")
        self.run_sync(self.eidolon, "--sync", False)
        (self.eidolon / "exchange/INDEX.md").write_bytes(original)
        (self.eidolon / "requirements/integration/other.md").symlink_to(self.eidolon / "exchange/README.md")
        self.run_sync(self.eidolon, "--sync", False)


if __name__ == "__main__":
    unittest.main()
