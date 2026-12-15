# Sandstorm tests

Run `make test` from the repository root. It builds the bundle and test apps,
installs the test dependencies, and starts a disposable Sandstorm server.
The runner uses the pinned Chrome version from `run-tests.sh`, downloading it
into `tests/.browsers` if necessary. The app tests also download packages from
`dl.sandstorm.org`.

To reuse an existing build with a fresh database, run
`tests/run-local.sh sandstorm-0-fast.tar.xz test-app.spk`. This also requires
the fixture built by `make tests/assets/meteor-testapp.spk`.

The disposable runner caches downloaded test apps in `tests/assets/downloads`.
GitHub Actions restores this directory across runs. Each file is checked against
its expected Sandstorm package ID before use. Set `SANDSTORM_TEST_SPK_CACHE=`
to an empty value to exercise remote installs for all downloaded apps.
Hacker CMS always uses the remote install path.

Workers share the first upload of each cached package and the Meteor test app
within a Playwright run. Each account still confirms its own installation.
Running either Meteor app test on its own exercises the upload.

## Selecting tests

```sh
TESTCASE="tests/grain.js" make test
TESTCASE="tests/grain.js Test grain anonymous user" make test
TESTCASE="apps/roundcube.js Sending Mail" make test
SKIP_UNITTESTS=true make test
RUN_XFAIL=true make test
```

Paths are relative to this directory. Titles must match exactly. Selecting a
file or case skips the Meteor and CLI suites. When a case shares a page with
earlier cases, the runner performs those steps first to set up the page.

`run-local.sh` defaults to `RUN_XFAIL=false`. Set it to `true` to include the
known failures. Direct runs include them unless explicitly disabled.
The upgrade test only runs when the release gate supplies its grain and account.

## Running against an existing test server

**These tests change the database and server settings.** Use an isolated
test server with dev accounts and testing methods enabled. From this directory
run `npm ci`, then `npm test`. The defaults are
`LAUNCH_URL=http://local.sandstorm.org:6080` and `SANDSTORM_DIR=/opt/sandstorm`.
Set `SANDSTORM_TESTAPP_PATH` to the absolute path of the built test app.
The mail and networking tests use the ports configured in `run-local.sh`.

## Debugging and writing tests

- Use `SHOW_BROWSER=true` to see Chrome or `PLAYWRIGHT_WORKERS=1` to run serially.
- From this directory, run `RUN_XFAIL=false npx playwright test --list` to check discovery.
- Full runs write CLI and server results to `reports/server.xml` and failure
  artifacts to `reports/server/`. Browser tests run even if that phase fails.
  Browser and targeted runs use `reports/results.xml` and `reports/artifacts/`.
  Open a trace with `npx playwright show-trace path/to/trace.zip`.
- Import `test` and `expect` from `../fixtures`. Each independent case gets a
  fresh context. Use `app.page` for the shell and `app.locator(selector)` for
  the current frame. Use `await app.grainFrame()` to enter the active grain
  and `app.shell()` to return to the shell.
- Keep dependent cases in a `sequence` as in `apps/roundcube.js`. The server
  project runs files that change global state one at a time before the
  parallel browser project. Add new such files to `serverFiles` in
  `playwright.config.js`.
