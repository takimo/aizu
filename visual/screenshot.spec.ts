import { test } from "@playwright/test";
import path from "path";
import fs from "fs";

// CI上で aizu --no-open -o で生成された HTML を読み込んでスクリーンショットを撮る
const HTML_DIR = path.resolve(__dirname, "../visual-out");

const FIXTURES = ["basic", "codeblock", "mermaid", "table_tasklist", "questions"];

for (const fixture of FIXTURES) {
  test(`screenshot: ${fixture}`, async ({ page }) => {
    const htmlPath = path.join(HTML_DIR, `${fixture}.html`);
    if (!fs.existsSync(htmlPath)) {
      throw new Error(`HTML not found: ${htmlPath}\nRun 'cargo run -- --no-open -o visual-out/' first.`);
    }

    await page.goto(`file://${htmlPath}`);

    // Mermaid のSVGレンダリングを待つ
    await page.waitForTimeout(2000);

    await page.screenshot({
      path: path.join(__dirname, `screenshots/${fixture}.png`),
      fullPage: true,
    });
  });
}
