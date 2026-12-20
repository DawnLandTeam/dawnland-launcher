import fs from 'node:fs';
import path from 'node:path';

const MARKER = '<!-- dawnland-e2e-report -->';
const RESULTS_PATH = path.resolve(process.cwd(), 'test-results', 'e2e-results.json');
const OUTPUT_DIR = path.resolve(process.cwd(), 'test-results');
const SUMMARY_PATH = path.join(OUTPUT_DIR, 'e2e-summary.md');
const COMMENT_PATH = path.join(OUTPUT_DIR, 'e2e-pr-comment.md');

/**
 * Parse CLI arguments for skipped and build-failed modes.
 */
function parseArgs(argv) {
  let skipped = false;
  let buildFailed = false;
  let reason = '';

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--skipped') {
      skipped = true;
    } else if (arg === '--build-failed') {
      buildFailed = true;
    } else if (arg === '--reason' && i + 1 < argv.length) {
      reason = argv[i + 1];
      i += 1;
    } else if (arg.startsWith('--reason=')) {
      reason = arg.slice('--reason='.length);
    }
  }

  return { skipped, buildFailed, reason };
}

/**
 * Strip ANSI escape sequences so Playwright errors render cleanly in Markdown.
 */
function stripAnsi(input) {
  // eslint-disable-next-line no-control-regex
  return String(input ?? '').replace(/\u001b\[[0-9;]*[A-Za-z]/g, '');
}

/**
 * Escape Markdown table cell delimiters and collapse newlines.
 */
function escapeCell(value) {
  return String(value ?? '')
    .replaceAll('|', '\\|')
    .replaceAll('\r', '')
    .replaceAll('\n', ' ')
    .trim();
}

/**
 * Format duration in milliseconds into a compact human-readable string.
 */
function formatDuration(ms) {
  const safeMs = Number.isFinite(ms) && ms > 0 ? Math.round(ms) : 0;
  if (safeMs < 1000) {
    return `${safeMs}ms`;
  }
  const totalSeconds = safeMs / 1000;
  if (totalSeconds < 60) {
    return `${totalSeconds.toFixed(1)}s`;
  }
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = Math.round(totalSeconds - minutes * 60);
  return `${minutes}m ${seconds}s`;
}

/**
 * Build GitHub workflow links from standard Actions environment variables.
 */
function getRunLinks() {
  const serverUrl = process.env.GITHUB_SERVER_URL || 'https://github.com';
  const repo = process.env.GITHUB_REPOSITORY || '';
  const runId = process.env.GITHUB_RUN_ID || '';
  const sha = process.env.GITHUB_SHA ? process.env.GITHUB_SHA.slice(0, 7) : 'local';
  const refName = process.env.GITHUB_HEAD_REF || process.env.GITHUB_REF_NAME || 'local';
  const eventName = process.env.GITHUB_EVENT_NAME || 'local';
  const prNumber = process.env.PR_NUMBER || '';

  const runUrl = repo && runId ? `${serverUrl}/${repo}/actions/runs/${runId}` : '';
  const summaryUrl = runUrl ? `${runUrl}#summary` : '';
  const checksUrl = repo && prNumber
    ? `${serverUrl}/${repo}/pull/${prNumber}/checks`
    : runUrl;
  const artifactName = prNumber ? `e2e-report-pr-${prNumber}` : (runId ? `e2e-report-pr-${runId}` : 'e2e-report');

  return {
    serverUrl,
    repo,
    runId,
    sha,
    refName,
    eventName,
    runUrl,
    summaryUrl,
    checksUrl,
    artifactName,
  };
}

/**
 * Normalize a Playwright test status using final retry outcome.
 */
function classifyTest(test) {
  const results = Array.isArray(test.results) ? test.results : [];
  if (test.status === 'flaky') {
    return 'flaky';
  }
  if (test.status === 'expected') {
    return 'passed';
  }
  if (test.status === 'unexpected') {
    return 'failed';
  }
  if (test.status === 'skipped') {
    return 'skipped';
  }
  if (results.length === 0) {
    return 'skipped';
  }
  const lastStatus = results[results.length - 1]?.status;
  if (lastStatus === 'passed') {
    return results.some((r) => r.status && r.status !== 'passed' && r.status !== 'skipped')
      ? 'flaky'
      : 'passed';
  }
  if (lastStatus === 'skipped') {
    return 'skipped';
  }
  return 'failed';
}

/**
 * Extract a concise error message from the last failed attempt.
 */
function extractFailureMessage(test) {
  const results = Array.isArray(test.results) ? test.results : [];
  for (let i = results.length - 1; i >= 0; i -= 1) {
    const result = results[i];
    if (result?.status === 'passed' || result?.status === 'skipped') {
      continue;
    }
    const raw =
      result?.error?.message ||
      result?.errors?.map((err) => err?.message || err?.stack || '').filter(Boolean).join('\n') ||
      result?.error?.stack ||
      `Test ended with status: ${result?.status || 'unknown'}`;
    const cleaned = stripAnsi(raw).trim();
    if (cleaned.length > 1500) {
      return `${cleaned.slice(0, 1500)}\n... (truncated, see Playwright HTML report artifact for full trace)`;
    }
    return cleaned;
  }
  return 'Test failed without an error message.';
}

/**
 * Recursively walk Playwright JSON suites and aggregate per-file metrics.
 */
function collectResults(report) {
  const fileMap = new Map();
  const failures = [];
  const totals = {
    total: 0,
    passed: 0,
    failed: 0,
    flaky: 0,
    skipped: 0,
    durationMs: 0,
  };

  function getFileEntry(rawFile) {
    const fileKey = (rawFile || 'unknown').replaceAll('\\', '/');
    if (!fileMap.has(fileKey)) {
      fileMap.set(fileKey, {
        file: fileKey,
        total: 0,
        passed: 0,
        failed: 0,
        flaky: 0,
        skipped: 0,
        durationMs: 0,
      });
    }
    return fileMap.get(fileKey);
  }

  function visitSuite(suite, parentFile, titlePath) {
    const currentFile = suite.file || parentFile;
    const nextPath = suite.title && suite.title !== suite.file
      ? [...titlePath, suite.title]
      : titlePath;

    if (Array.isArray(suite.specs)) {
      for (const spec of suite.specs) {
        const specFile = spec.file || currentFile || 'unknown';
        const specTitle = [...nextPath, spec.title].filter(Boolean).join(' > ');
        const tests = Array.isArray(spec.tests) ? spec.tests : [];

        for (const test of tests) {
          const outcome = classifyTest(test);
          const results = Array.isArray(test.results) ? test.results : [];
          const testDuration = results.reduce((sum, r) => sum + (Number(r?.duration) || 0), 0);
          const entry = getFileEntry(specFile);

          totals.total += 1;
          totals[outcome] += 1;
          totals.durationMs += testDuration;

          entry.total += 1;
          entry[outcome] += 1;
          entry.durationMs += testDuration;

          if (outcome === 'failed') {
            failures.push({
              file: entry.file,
              title: specTitle || spec.title || 'Unnamed test',
              attempts: results.length,
              durationMs: testDuration,
              error: extractFailureMessage(test),
            });
          }
        }
      }
    }

    if (Array.isArray(suite.suites)) {
      for (const child of suite.suites) {
        visitSuite(child, currentFile, nextPath);
      }
    }
  }

  if (Array.isArray(report?.suites)) {
    for (const rootSuite of report.suites) {
      visitSuite(rootSuite, rootSuite.file || '', []);
    }
  }

  const topLevelErrors = Array.isArray(report?.errors)
    ? report.errors.map((err) => stripAnsi(err?.message || err?.stack || String(err)).trim()).filter(Boolean)
    : [];

  if (Number.isFinite(report?.stats?.duration) && report.stats.duration > 0) {
    totals.durationMs = report.stats.duration;
  }

  const suites = Array.from(fileMap.values()).sort((a, b) => a.file.localeCompare(b.file));
  return { totals, suites, failures, topLevelErrors };
}

/**
 * Render status indicator for a single test suite row.
 */
function suiteStatusLabel(entry) {
  if (entry.failed > 0) {
    return '❌ Failed';
  }
  if (entry.flaky > 0) {
    return '⚠️ Flaky';
  }
  if (entry.passed === 0 && entry.skipped > 0) {
    return '⏭️ Skipped';
  }
  return '✅ Passed';
}

/**
 * Build suite breakdown Markdown table.
 */
function buildSuiteTable(suites) {
  const lines = [
    '| Suite | Status | Passed | Failed | Flaky | Skipped | Duration |',
    '| :--- | :---: | :---: | :---: | :---: | :---: | :---: |',
  ];

  for (const entry of suites) {
    lines.push(
      `| \`${escapeCell(entry.file)}\` | ${suiteStatusLabel(entry)} | ${entry.passed} | ${entry.failed} | ${entry.flaky} | ${entry.skipped} | ${formatDuration(entry.durationMs)} |`
    );
  }

  return lines.join('\n');
}

/**
 * Build Markdown reports for skipped mode (e.g., docs-only PRs).
 */
function buildSkippedReports(reason, links) {
  const displayReason = reason || 'No runtime code changes detected.';
  const linksLine = links.runUrl
    ? `[Workflow Run](${links.runUrl}) · [Job Summary](${links.summaryUrl}) · [Checks](${links.checksUrl})`
    : 'Local run';

  const summary = [
    '## ⏭️ Dawnland Launcher E2E Tests — Skipped',
    '',
    `> **Reason**: ${escapeCell(displayReason)}`,
    '',
    '| Metric | Value |',
    '| :--- | :--- |',
    '| Status | ⏭️ Skipped (gate passed) |',
    `| Branch | \`${links.refName}\` |`,
    `| Commit | \`${links.sha}\` |`,
    `| Event | \`${links.eventName}\` |`,
    '',
    'This PR did not modify application code requiring an E2E build/run, so the required check passed immediately to avoid blocking the merge.',
    '',
    linksLine,
    '',
  ].join('\n');

  const comment = [
    MARKER,
    '### ⏭️ E2E Tests Skipped',
    '',
    `> **Reason**: ${escapeCell(displayReason)}`,
    '',
    `Commit \`${links.sha}\` (\`${links.refName}\`) passed the E2E gate without rebuilding.`,
    '',
    linksLine,
    '',
  ].join('\n');

  return { summary, comment };
}

/**
 * Build Markdown reports when the E2E binary build failed before Playwright ran.
 */
function buildFailedBuildReports(links) {
  const linksLine = links.runUrl
    ? `[Workflow Run](${links.runUrl}) · [Job Summary](${links.summaryUrl}) · [Checks](${links.checksUrl})`
    : 'Local run';

  const summary = [
    '## ❌ Dawnland Launcher E2E Tests — Build Failed',
    '',
    '> `pnpm run build:e2e` failed before Playwright tests could execute.',
    '',
    '| Metric | Value |',
    '| :--- | :--- |',
    '| Status | ❌ Build Failed |',
    `| Branch | \`${links.refName}\` |`,
    `| Commit | \`${links.sha}\` |`,
    `| Event | \`${links.eventName}\` |`,
    `| Artifact | \`${links.artifactName}\` |`,
    '',
    'Please inspect the build step logs in GitHub Actions to resolve the compilation issue.',
    '',
    linksLine,
    '',
  ].join('\n');

  const comment = [
    MARKER,
    '### ❌ E2E Tests — Build Failed',
    '',
    `\`pnpm run build:e2e\` failed on commit \`${links.sha}\` (\`${links.refName}\`) before Playwright tests could run.`,
    '',
    `Check the build logs: ${linksLine}`,
    '',
  ].join('\n');

  return { summary, comment };
}

/**
 * Build Markdown reports from a Playwright JSON output file.
 */
function buildTestReports(parsed, links, missingJson) {
  const { totals, suites, failures, topLevelErrors } = parsed;
  const hasFailure = missingJson || totals.failed > 0 || topLevelErrors.length > 0;
  const badge = hasFailure
    ? '❌ Failed'
    : totals.flaky > 0
      ? '⚠️ Passed with Flaky Tests'
      : '✅ Passed';

  const linksLine = links.runUrl
    ? `[Workflow Run](${links.runUrl}) · [Job Summary](${links.summaryUrl}) · [Checks](${links.checksUrl})`
    : 'Local run';

  const summaryLines = [
    `## ${badge} — Dawnland Launcher E2E Tests`,
    '',
    '| Total | Passed | Failed | Flaky | Skipped | Duration | Branch | Commit | Event |',
    '| :---: | :---: | :---: | :---: | :---: | :---: | :--- | :---: | :--- |',
    `| ${totals.total} | ${totals.passed} | ${totals.failed} | ${totals.flaky} | ${totals.skipped} | ${formatDuration(totals.durationMs)} | \`${links.refName}\` | \`${links.sha}\` | \`${links.eventName}\` |`,
    '',
  ];

  if (missingJson) {
    summaryLines.push(
      '> ⚠️ `test-results/e2e-results.json` was not found. Playwright may have crashed before writing the report.',
      ''
    );
  }

  if (suites.length > 0) {
    summaryLines.push('### Suite Breakdown', '', buildSuiteTable(suites), '');
  }

  if (topLevelErrors.length > 0) {
    summaryLines.push('### Global Errors', '');
    for (const err of topLevelErrors) {
      summaryLines.push('```text', err, '```', '');
    }
  }

  if (failures.length > 0) {
    summaryLines.push(`### Failure Details (${failures.length})`, '');
    for (const failure of failures) {
      summaryLines.push(
        `<details>`,
        `<summary>❌ <code>${escapeCell(failure.file)}</code> — ${escapeCell(failure.title)} (${failure.attempts} attempt(s), ${formatDuration(failure.durationMs)})</summary>`,
        '',
        '```text',
        failure.error,
        '```',
        '',
        '</details>',
        ''
      );
    }
  }

  summaryLines.push(
    '### Coverage & Artifacts',
    '',
    '- Baseline coverage matrix: [`docs/E2E_COVERAGE.md`](./docs/E2E_COVERAGE.md) (15 suites covering core features and IPC workflows).',
    `- Downloadable artifact: \`${links.artifactName}\` (Playwright HTML report, failure screenshots, traces, JUnit/JSON results, and \`e2e/tauri-worker-*-last.log\`; retained for 14 days).`,
    '',
    linksLine,
    ''
  );

  const commentLines = [
    MARKER,
    `### ${badge} — Dawnland Launcher E2E Tests`,
    '',
    '| Total | Passed | Failed | Flaky | Skipped | Duration |',
    '| :---: | :---: | :---: | :---: | :---: | :---: |',
    `| ${totals.total} | ${totals.passed} | ${totals.failed} | ${totals.flaky} | ${totals.skipped} | ${formatDuration(totals.durationMs)} |`,
    '',
  ];

  if (suites.length > 0) {
    commentLines.push(buildSuiteTable(suites), '');
  }

  if (missingJson) {
    commentLines.push('> ⚠️ Playwright JSON report (`test-results/e2e-results.json`) was missing.', '');
  } else if (failures.length > 0) {
    commentLines.push(
      `> ${failures.length} test(s) failed. Expand failure details in the [Job Summary](${links.summaryUrl || links.runUrl || '#'}) or download artifact \`${links.artifactName}\`.`,
      ''
    );
  }

  commentLines.push(
    `Commit: \`${links.sha}\` (\`${links.refName}\`)`,
    '',
    linksLine,
    ''
  );

  return {
    summary: summaryLines.join('\n'),
    comment: commentLines.join('\n'),
  };
}

/**
 * Entry point: generate Job Summary & PR comment Markdown files.
 */
function main() {
  const args = parseArgs(process.argv.slice(2));
  const links = getRunLinks();

  let reports;
  if (args.skipped) {
    reports = buildSkippedReports(args.reason, links);
  } else if (args.buildFailed) {
    reports = buildFailedBuildReports(links);
  } else if (fs.existsSync(RESULTS_PATH)) {
    const raw = fs.readFileSync(RESULTS_PATH, 'utf8');
    const json = JSON.parse(raw);
    reports = buildTestReports(collectResults(json), links, false);
  } else {
    reports = buildTestReports(
      {
        totals: { total: 0, passed: 0, failed: 0, flaky: 0, skipped: 0, durationMs: 0 },
        suites: [],
        failures: [],
        topLevelErrors: [],
      },
      links,
      true
    );
  }

  fs.mkdirSync(OUTPUT_DIR, { recursive: true });
  fs.writeFileSync(SUMMARY_PATH, reports.summary, 'utf8');
  fs.writeFileSync(COMMENT_PATH, reports.comment, 'utf8');

  const stepSummaryPath = process.env.GITHUB_STEP_SUMMARY;
  if (stepSummaryPath) {
    fs.appendFileSync(stepSummaryPath, `${reports.summary}\n`, 'utf8');
  }
}

main();
