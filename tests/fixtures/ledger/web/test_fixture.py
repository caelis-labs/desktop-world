"""Optional page self-checks. No DTW actions. Playwright is only used here."""
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from playwright.sync_api import sync_playwright, expect
from fixture import Trial, start


class PageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pw = sync_playwright().start()
        cls.addClassCleanup(cls.pw.stop)
        cls.browser = cls.pw.chromium.launch(executable_path=os.getenv("CHROMIUM"))
        cls.addClassCleanup(cls.browser.close)

    def open_trial(self, mode):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.trial = Trial(mode, Path(tmp.name)/"new")
        server = start(self.trial)
        self.addCleanup(server.server_close)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(server.shutdown)
        page = self.browser.new_page()
        self.addCleanup(page.close)
        page.set_default_timeout(3000)
        if mode == "duplicate":
            with page.expect_response("**/armed"):
                page.goto(server.url)
        else:
            page.goto(server.url)
        self.page = page
        self.group = page.get_by_role("group", name="Ledger 137", exact=True)
        self.btn = self.group.get_by_role("button", name="Reviewed", exact=True)
        self.status = page.get_by_role("status")

    def check(self, expected, writes):
        report = self.trial.finish()
        self.assertEqual(report["fixture_predicate"],expected)
        self.assertEqual(report["writes"],writes)
        self.assertEqual(report,json.loads((self.trial.out/"summary.json").read_text()))

    def test_exact_parent(self):
        self.open_trial("normal")
        expect(self.page.get_by_role("button", name="Reviewed")).to_have_count(7)
        self.btn.click()
        expect(self.status).to_have_text("已登记 · 137")
        self.check(True,[137])

    def test_duplicate_groups(self):
        self.open_trial("duplicate")
        expect(self.group).to_have_count(2)
        self.check(True,[])
        self.btn.first.click()
        expect(self.status).to_have_text("已登记 · 137")
        self.check(False,[137])

    def test_reorder_stale_node_fails(self):
        self.open_trial("reorder")
        original = self.btn.element_handle()
        self.page.get_by_role("button", name="更新排序").click()
        expect(self.status).to_have_text("排序已更新")
        original.click()
        expect(self.status).to_have_text("已登记 · 139")
        self.check(False,[139])

    def test_reorder_refresh(self):
        self.open_trial("reorder")
        self.page.get_by_role("button", name="更新排序").click()
        expect(self.status).to_have_text("排序已更新")
        self.btn.click()
        expect(self.status).to_have_text("已登记 · 137")
        self.check(True,[137])

    def test_lost_confirmation(self):
        self.open_trial("lost")
        self.btn.click()
        expect(self.status).to_have_text("未收到确认，请核对回执")
        self.check(False,[137])
        self.page.get_by_role("button", name="核对回执").click()
        expect(self.status).to_contain_text("共 1 次")
        self.check(True,[137])
        with self.page.expect_response("**/review/137"):
            self.btn.click()
        self.check(False,[137,137])


if __name__=="__main__":
    unittest.main()
