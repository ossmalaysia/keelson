# pdf.js 5.7.284 (legacy build)

Unmodified copies of `legacy/build/pdf.min.mjs` and `legacy/build/pdf.worker.min.mjs`
from the npm package `pdfjs-dist@5.7.284` (Mozilla, Apache License 2.0, see LICENSE).
npm integrity of the package: sha512-h4EdYQczmGhbOlqc3PPZwxevn7ApdWPbovAuWXOB/DjIyigSnwfy2oze7c6mRcSr9XgLp3eN3EeL4DyySTPMFw==

The engine serves them at `/assets/pdfjs-5.7.284/` (keelson-core `asset()`); the screen's PDF
viewer loads them only when a PDF is opened. The legacy build is used on purpose: it carries
the syntax older Android WebViews and iOS Safari need.
To update: replace both files from the new version's package, change the version in the path
in `asset()` and in ui/index.html, and update this file and NOTICE.
