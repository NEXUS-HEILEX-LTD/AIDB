#!/usr/bin/env python3
"""Smoke test for the AIDB admin UI: visits each page, reports console errors and saves
screenshots for review.

Usage:
    pip install playwright && playwright install chromium
    (cd frontend && npm ci && npm run build)
    cargo run -p aidb-server -- --data-dir /tmp/aidb-ui start --ui-dir frontend/dist
    python3 scripts/ui_smoke_test.py            # or AIDB_UI_URL=http://host:port python3 ...
"""

import os
import tempfile

from playwright.sync_api import sync_playwright

BASE_URL = os.environ.get("AIDB_UI_URL", "http://127.0.0.1:8080").rstrip("/")

# A private, freshly created directory: a fixed path under /tmp could be pre-created or
# symlinked by another local user
OUTPUT_DIR = tempfile.mkdtemp(prefix="aidb_ui_test_")

def test_aidb_ui():
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        page = browser.new_page(viewport={"width": 1280, "height": 800})

        print(f"Testing AIDB UI on {BASE_URL}")

        # Test 1: Dashboard page
        print("\n=== Testing Dashboard ===")
        page.goto(f'{BASE_URL}/')
        page.wait_for_load_state('networkidle')
        page.screenshot(path=f'{OUTPUT_DIR}/01_dashboard.png', full_page=True)
        print(f"Screenshot saved: {OUTPUT_DIR}/01_dashboard.png")

        # Check for key elements
        title = page.title()
        print(f"Page title: {title}")

        # Find navigation elements
        nav_links = page.locator('nav a, aside a').all()
        print(f"Navigation links found: {len(nav_links)}")
        for link in nav_links[:5]:
            text = link.inner_text()
            print(f"  - {text}")

        # Test 2: Memories page
        print("\n=== Testing Memories Page ===")
        memories_link = page.locator('a[href*="memories"], a:has-text("Memories")').first
        if memories_link.count() > 0:
            memories_link.click()
            page.wait_for_load_state('networkidle')
            page.screenshot(path=f'{OUTPUT_DIR}/02_memories.png', full_page=True)
            print(f"Screenshot saved: {OUTPUT_DIR}/02_memories.png")
        else:
            print("Could not find Memories link, trying direct navigation")
            page.goto(f'{BASE_URL}/memories')
            page.wait_for_load_state('networkidle')
            page.screenshot(path=f'{OUTPUT_DIR}/02_memories.png', full_page=True)

        # Test 3: Query page
        print("\n=== Testing Query Page ===")
        page.goto(f'{BASE_URL}/query')
        page.wait_for_load_state('networkidle')
        page.screenshot(path=f'{OUTPUT_DIR}/03_query.png', full_page=True)
        print(f"Screenshot saved: {OUTPUT_DIR}/03_query.png")

        # Test 4: Settings page
        print("\n=== Testing Settings Page ===")
        page.goto(f'{BASE_URL}/settings')
        page.wait_for_load_state('networkidle')
        page.screenshot(path=f'{OUTPUT_DIR}/04_settings.png', full_page=True)
        print(f"Screenshot saved: {OUTPUT_DIR}/04_settings.png")

        # Test 5: Check for console errors
        print("\n=== Checking Console Logs ===")
        errors = []
        page.on("console", lambda msg: errors.append(msg) if msg.type == "error" else None)
        page.goto(f'{BASE_URL}/')
        page.wait_for_load_state('networkidle')
        page.wait_for_timeout(2000)

        if errors:
            print(f"Console errors found: {len(errors)}")
            for err in errors[:5]:
                print(f"  - {err.text}")
        else:
            print("No console errors found")

        # Test 6: Check responsive design (mobile)
        print("\n=== Testing Mobile View ===")
        page.set_viewport_size({"width": 375, "height": 667})
        page.goto(f'{BASE_URL}/')
        page.wait_for_load_state('networkidle')
        page.screenshot(path=f'{OUTPUT_DIR}/05_mobile_dashboard.png', full_page=True)
        print(f"Screenshot saved: {OUTPUT_DIR}/05_mobile_dashboard.png")

        # Test 7: Dark theme (if available)
        print("\n=== Testing Theme Toggle ===")
        page.set_viewport_size({"width": 1280, "height": 800})
        page.goto(f'{BASE_URL}/settings')
        page.wait_for_load_state('networkidle')

        # Look for theme toggle
        theme_button = page.locator('button:has-text("Light"), button:has-text("Dark"), [data-theme]').first
        if theme_button.count() > 0:
            print("Theme toggle found")

        browser.close()

        print(f"\n=== Test Complete ===")
        print(f"Screenshots saved to: {OUTPUT_DIR}")
        print("Review screenshots to assess UI quality")

if __name__ == "__main__":
    test_aidb_ui()
