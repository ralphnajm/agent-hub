// Run by Playwright's MCP server for each tab an agent uses (`--init-page`).
// Chrome gives no picture of a tab that isn't in front, and threads share its window: a screenshot
// brings its tab there first, and again when another thread's tab came in between.
const patched = Symbol("agent-hub");

function inFront(screenshot, page) {
  return async function (options = {}) {
    for (let left = 3; ; left--) {
      await page(this).bringToFront();
      try {
        // The last try has the server's own time limit.
        return await screenshot.call(this, left > 1 ? { ...options, timeout: 2000 } : options);
      } catch (error) {
        if (left <= 1 || error?.name !== "TimeoutError") throw error;
      }
    }
  };
}

exports.default = async ({ page }) => {
  page.screenshot = inFront(page.screenshot, (page) => page);
  // An element's: every tab's have the one prototype.
  const locator = Object.getPrototypeOf(page.locator("html"));
  if (locator[patched]) return;
  locator[patched] = true;
  locator.screenshot = inFront(locator.screenshot, (locator) => locator.page());
};
