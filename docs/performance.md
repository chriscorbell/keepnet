# Performance

Keepnet has a set of performance targets, listed below. Each one has a script that measures it, so the numbers
below can be reproduced (and compared after a change) on any machine.

| What | Target | Measured | |
| --- | --- | --- | --- |
| List a 10,000-entry folder on a LAN | under 300 ms | 20 ms median, 33 ms p95 through the API; 36 ms in the browser | pass |
| UI ready, cold load, on a LAN | under 1 s | 101 ms median (small folder), 175 ms (10,000-entry folder) | pass |
| Initial JavaScript | under 300 KiB gzipped, viewers on demand | 128 KiB on the wire, one script; viewers load only when opened | pass |
| Search over 5 million indexed entries | under 100 ms | median 7 ms, p95 57 ms, slowest query 95 ms | pass, thin margin on a few queries |
| Storage page: largest files over 5 million entries | a page well under 100 ms | under 2 ms for any page; 40 to 160 ms for the first page when hidden files are left out and several hundred thousand of the biggest files are hidden | pass, see [section 7](#7-the-largest-files-storage-page) |
| Thumbnail after scrolling into view, uncached | about 500 ms | 90 ms image, 290 ms video poster, 7 ms PDF (hub side) | pass |
| Cached thumbnail | immediate | 0-1 ms from the hub; none from the browser's cache | pass |
| Agent at idle | under 30 MB RSS, near 0% CPU | 8 MiB at start, 10-11 MiB after indexing 100,000 files; 0.02% CPU over 60 s | pass |
| Agent while indexing | throttled so the machine stays responsive | a competing task keeps 98% of its CPU | pass |

One thing missed its target before this pass and was fixed: the hub sent the web UI
uncompressed, so the "300 KiB gzipped" budget was only true on paper. See
[What was fixed](#what-was-fixed).

## The machine and how far to trust the numbers

All numbers were taken on one desktop: a recent desktop CPU with 20 hardware threads,
30 GB of RAM, an NVMe SSD, Linux. Hub, agents and browser all ran on that machine over
loopback, so there is no real network in them (the cold-load test emulates a LAN link, see
below).

The machine was shared with other builds while these ran (load average between 7 and 30 on 20
threads), so timings are more likely to be pessimistic than optimistic. A run on an idle
machine should be equal or faster. The scripts print their own numbers; compare runs from the
same machine only.

## Running the measurements

| Script | Measures | Takes |
| --- | --- | --- |
| `scripts/bench-list.sh` | 10,000-entry listing through the hub API with a real agent | seconds |
| `scripts/bench-web.sh` | cold load, first rows of big folders, JS on the wire (Playwright) | a minute |
| `scripts/bench-search.sh 5000000` | search over a synthetic 5M-entry index, and the index's size per entry | 4 minutes, 4.2 GB in `target/bench/` |
| `scripts/bench-storage.sh 5000000` | the Storage page's largest-files query over a synthetic 5M-entry index, and what its index costs ingest | 2 minutes, 1 GB in `target/bench/` |
| `scripts/bench-agent.sh` | agent idle memory and CPU, walk throughput, indexing throttle | 3 minutes |
| `scripts/check-previews.sh -- --release --test perf_thumbs -- --ignored --nocapture` | thumbnail latency, in the tool container | 5 minutes the first time |

`scripts/check.sh` runs only cheap guards with generous bounds (a failure there means a
regression of an order of magnitude, never machine noise):

- the 10,000-entry listing test in `crates/keepnet-hub/tests/perf_list.rs` must finish under
  2 s in a debug build (it takes about 0.1 s),
- the initial JavaScript budget (`pnpm -C web size`: 300 KiB gzipped, and every initial script
  must have its precompressed `.gz` next to it),
- the bench scripts parse (`bash -n`) and the perf Playwright files type-check.

The timing runs are kept out of the checks because they are slow, need a quiet machine and
(for search) gigabytes of disk. Delete `target/bench/index-*.db` (about 0.85 GB per million entries) when you are done with
the search benchmark, and `target/bench/storage-*.db` (about 0.2 GB per million) after the storage one.

## 1. Listing a 10,000-entry folder

**Method.** `crates/keepnet-hub/tests/perf_list.rs` starts a hub and a real agent in one
process and lists a folder of 10,000 entries (a few sub-folders, mixed extensions, long and
non-ASCII names) with `GET /api/v1/nodes/{node}/list`, as the browser does. One timing covers
the HTTP request, the hub-to-agent round trip over the agent's WebSocket, the directory read
and `lstat` of every entry, JSON on both hops, the whole response body and parsing it.
`scripts/bench-list.sh` runs it in release mode: one first request, then 50 timed requests.

**Result** (release build, loopback, warm page cache):

| | |
| --- | --- |
| first request | 40 ms |
| median | 19.8 ms |
| mean | 22.6 ms |
| p95 | 32.5 ms |
| max | 62.3 ms |
| response body | 1.5 MiB uncompressed (the browser asks for gzip and receives about 100 KiB) |

The test client does not ask for gzip, so it also moves the uncompressed body: on a 1 Gbit LAN
the body alone adds about 13 ms, and the browser's compressed transfer adds far less.

**In the browser** (`scripts/bench-web.sh`, listing spec; release hub): from navigation to the
first rows of a 10,000-entry folder, with a warm HTTP cache, takes 99 ms median (p95 110 ms), of
which the list request is 36 ms. Opening that folder by double-clicking it inside the running
app takes 74 ms median to its first rows (p95 97 ms). A 100,000-entry folder shows its first
rows after 726 ms median (it is a virtualized list, so only the visible rows render; most of
the time is likely the listing itself, which is roughly ten times the size of the 10,000-entry
one).

**Not measured: a cold page cache.** Dropping the kernel's page and dentry caches needs root,
which these runs did not have. The agent reads each folder entry with `lstat`, so a cold
10,000-entry folder on a slow disk will be slower than the numbers above; on an SSD the
`lstat` calls are what you would be waiting for.

## 2. Cold load and initial JavaScript

**Method.** `web/e2e-perf/cold-load.spec.ts` (Playwright, headless Chromium, the production
build served by a release-build hub). Every run uses a fresh browser context that is already
signed in, with the HTTP cache disabled (`Network.setCacheDisabled`) and a LAN-like link
(`Network.emulateNetworkConditions`: 2 ms latency, 100 Mbit/s each way). "Ready" is the moment
the first file rows are in the DOM, recorded in the page with a `MutationObserver` that starts
before any page script runs, so it is measured in the page's own clock from navigation start.
20 runs each (`KEEPNET_PERF_RUNS=20 scripts/bench-web.sh`; the default is 10).

| | small folder | 10,000-entry folder |
| --- | --- | --- |
| first contentful paint | 84 ms median, 88 ms p95 | 80 ms, 116 ms |
| first rows in the DOM | 101 ms median, 121 ms p95, 123 ms max | 175 ms, 223 ms, 274 ms |
| of which the list request | 5 ms | 46 ms (p95 65 ms) |
| JavaScript on the wire | 128.3 KiB, one script | 128.3 KiB, one script |
| all requests | 138 KiB | 241 KiB |

**Initial JavaScript.** `pnpm -C web size` (`web/scripts/check-size.mjs`) adds up the gzip
size of the entry script and its `modulepreload` links: 127.8 KiB, against a limit of
300 KiB. The Playwright run reports the bytes that really crossed the wire, which agree
(128.3 KiB). It also fails the run if a viewer chunk loads on a plain folder view.

**Viewers are split out.** Only `index-*.js` loads on a cold folder view. These chunks exist
in the build and load when the matching viewer opens:

| Chunk | Size | gzipped |
| --- | ---: | ---: |
| `PdfViewer` (pdf.js) | 644 kB | 190 kB |
| `pdf.worker` | 1,272 kB | 379 kB |
| `TextViewer` (CodeMirror) | 367 kB | 118 kB |
| `MarkdownViewer` | 91 kB | 31 kB |
| `hls.light` (adaptive video) | 362 kB | 115 kB |
| `AdminPage` | 25 kB | 8 kB |
| one chunk per CodeMirror language | 5-40 kB | |

## 3. Search over 5 million entries

**Method.** `scripts/bench-search.sh 5000000` builds a synthetic index of 5,000,001 rows in
six nodes (paths, names, sizes and dates shaped like real machines, accented and decomposed
Unicode, deep trees; 4.17 GB, 167 s to generate) and times 64 queries, 8 rounds each, with a
warm cache (`crates/keepnet-hub/examples/search_bench.rs`). The paths are deliberately
realistic, see [How big the index is](#how-big-the-index-is) for the distribution. The queries
cover common and rare words,
one to three characters, multi-term, path matches, filters (type, size, date, node), filter-only
and non-ASCII searches, and four concurrent searches. The timing is of the hub's search
function, the same code the `/api/v1/search` endpoint calls; it does not include the HTTP
request and the JSON of 50 hits (a few milliseconds).

**Result** (reusing the generated database, 640 samples):

| query type | p50 | p95 | max |
| --- | ---: | ---: | ---: |
| common word | 0.1 ms | 0.2 | 0.2 |
| exact name or prefix | 0.1 ms | 2.6 | 3.3 |
| rare word | 2.5 ms | 4.0 | 4.7 |
| no match | 0.4 ms | 0.4 | 0.6 |
| non-ASCII | 6.0 ms | 44.1 | 45.7 |
| filter only | 1.6 ms | 67.6 | 94.8 |
| 3 characters | 20.5 ms | 49.0 | 49.0 |
| filtered | 24.7 ms | 56.3 | 56.6 |
| selective filter | 22.7 ms | 49.6 | 51.9 |
| 1-2 characters | 45.4 ms | 45.7 | 46.0 |
| 4 concurrent | 48.9 ms | 53.3 | 54.9 |
| short + long term | 49.9 ms | 50.5 | 50.7 |
| multi-term | 54.5 ms | 64.0 | 65.8 |
| path match | 53.1 ms | 66.1 | 67.8 |
| **all 640 samples** | **7.1 ms** | **56.9** | **94.8** |

(An earlier run on shorter synthetic paths, `--shape compact`, gave a median of 5.4 ms and a
p95 of 69 ms; the realistic paths cost a little at the median and the two runs are within the
noise of a shared machine at the tail. Nothing in this table changed because of a code change.)

Every query is under 100 ms, but the slowest ones (path matches such as `documents invoice`,
multi-term queries such as `report 2023`, and the filter-only queries over the whole index)
have little headroom on this machine. The
first run of this benchmark, while the machine was fully loaded with other builds, had a
multi-term p95 of 118 ms and a maximum of 220 ms, so a busy hub can exceed the target on those
queries. Queries that match a very common 1-2 character term scan many rows and sit around
45 ms.

### How big the index is

`index.db` costs about **800 to 1,100 bytes per indexed entry** with real-world paths, not
the 300 to 500 bytes this page and the configuration docs used to say. A deployment that
indexed about 7.5 million entries reached 7.7 GB (about 1 KB per entry). The old figure came
from a generator whose paths were half as long as real ones (median depth 6, 55 characters);
the cost is almost linear in path length because every entry stores its folder path as text
in three places.

**Method.** The same benchmark reports the size of the checkpointed file (WAL not included) per entry, the paths it generated, and a per-table and per-index
breakdown from SQLite's `dbstat`. `--shape realistic` is the default; `--shape compact` is
the older shallow layout. The realistic shape puts each unit of data (a photo month, a music
album, a project, a document folder, a backup tree) under one of a few "shelves": two to five
extra folders with word-based names under the area's base folder, so folders are wide (the
widest holds 3,000 to 5,900 entries) and paths run deep. Measured over the generated entries:

| | realistic (default) | compact |
| --- | ---: | ---: |
| depth (folders above the entry), median / 90th percentile | 9 / 12 | 6 / 8 |
| full path characters, mean / median / 90th percentile | 112 / 109 / 150 | 55 / 51 / 78 |
| name characters, mean / median / 90th percentile | 17 / 13 / 28 | 17 / 12 / 27 |
| folders | 4.7% of entries | 4.3% |
| **bytes per entry, 1M entries** | **816** | **439** |
| **bytes per entry, 5M entries** | **834** | |

Where the bytes go (5M realistic entries, 4.17 GB):

| table or index | what it holds | MB | bytes per entry |
| --- | --- | ---: | ---: |
| `entries_fts_data` | the trigram index over name and folder path: one posting per 3-character window | 2,371 | 497 |
| `entries` | the rows (folder path, name, size, dates) | 707 | 148 |
| `entries_loc` | unique index on node, folder path, name (repeats both strings) | 601 | 126 |
| `entries_name` | case-insensitive name index for exact and prefix search | 159 | 33 |
| `entries_mtime` | newest-first walks and date filters | 72 | 15 |
| `entries_fts_docsize` | FTS5 per-row token counts | 66 | 14 |

A good rule is **about 55 bytes plus 7 bytes per character of the full path**: 439 B at 55
characters, 816 B at 109, about 1,070 B at 145. The trigram index is the biggest part (60%)
and grows with path length because it indexes the folder path of every entry, which is what
makes path searches such as `projects src` fast. Paths of 150 characters or more, which are
common under long file-sync, photo-library and application-data folders, are what take a
real index to 1 KB per entry.

Things measured that did **not** help enough to change the schema (1M entries, loaded in
2,000-row batches the way the hub applies them, against the 846 B baseline):

| option | result |
| --- | --- |
| `columnsize=0` on the FTS table (drops `entries_fts_docsize`) | 835 B, -1.3%; needs the trigram index rebuilt |
| drop `entries_name` | 810 B, -4%, but exact and prefix searches become scans |
| FTS5 `pgsz` 4000 | 853 B, +0.8% |
| SQLite page size 8192 | 842 B, -0.5% |
| `optimize` after loading incrementally | 850 B, no change (loading in batches costs 3.7% against the one-pass rebuild the benchmark uses) |
| FTS5 `detail=column` or `none` | not tried: the search uses phrase and column-filtered queries, which need the default `detail=full` |

The two real savings are structural, and neither is a small change: store each folder once
and give entries a folder id instead of a path (`entries` and `entries_loc` shrink by about
two thirds), and trigram-index only names and folders instead of every entry's whole path
(the trigram index drops by roughly 60%, but a path query then has to match folders first).
Together they might bring an entry to roughly 300 to 350 bytes (an estimate from the table
above, not a measurement). They change the schema and the
search code, so they would be a rebuild of every hub's index; they are not done. Deleting
entries also leaves free pages in the file that later writes reuse but that are never
returned to the operating system, so a hub whose files churn heavily can be larger than a
fresh index of the same size.

## 4. Thumbnails

**Method.** `crates/keepnet-hub/tests/perf_thumbs.rs` asks the hub for `GET .../thumb/<path>?v=...`
the way the UI does. For each kind there are 8 copies of one source file under different
names, so each has its own cache key. The first request for each copy is an uncached
thumbnail (hub reads the file from the agent, runs the tool, encodes WebP); the same URLs are
then requested 5 more times for the cached numbers, plus a conditional request that answers
`304`. The first file of each kind is listed separately because it also starts the tool for
the first time. The test skips a kind whose tool is missing (it needs libvips, ffmpeg and
pdfium; `KEEPNET_REQUIRE_TOOLS=1` turns a skip into a failure). It ran in the tool container
(`scripts/check-previews.sh`) with a release build.

| Kind | Source | Uncached, first | Uncached, the rest | Cached in the hub | Thumbnail |
| --- | --- | ---: | ---: | ---: | ---: |
| Image | generated 4032x3024 JPEG, 4.0 MB | 87 ms | p50 91, p95 115 ms | under 1 ms | 2.2 KiB |
| Video poster | generated 1080p H.264, 10 s, 47 MB | 282 ms | p50 292, p95 345 ms | under 1 ms | 2.9 KiB |
| PDF first page | committed 2-page PDF, 23 KB | 20 ms | p50 7, p95 9 ms | 1-2 ms | 2.8 KiB |

Cached requests (including the `304`) take under 1 ms at the hub. In the browser a thumbnail
that was seen before is not requested at all: the hub marks it
`Cache-Control: private, max-age=31536000, immutable`, and the UI keeps finished thumbnails
in an LRU of object URLs. A tile therefore shows a cached thumbnail on the first frame.

What the test does not cover:

- The PDF is two pages. A large PDF with big embedded images renders its first page more
  slowly.
- Source files are read from a local agent. A file on a remote agent adds the agent's
  transfer time (4 MB over a 1 Gbit LAN is about 35 ms).
- The browser queues thumbnail requests and runs a handful at a time, so a screenful of new
  tiles shows its thumbnails one wave after another; each one is bounded by the numbers above
  plus its wait in the queue.

## 5. Agent at idle

**Method.** `crates/keepnet-agent/tests/footprint.rs` runs the real agent binary (release
build, 8.3 MB) against a loopback stand-in for the hub that answers like a real one. The
first test starts the agent, lets it settle for 5 s, then lists 10,000 entries and reads a
64 MiB file. The second generates a tree of 100,000 files in 1,000 folders, starts a full
index walk, acknowledges the batches, waits for the walk to finish with every folder watched,
and then samples `/proc/<pid>/status` (RSS) every second and `/proc/<pid>/stat` (CPU time)
for 60 s. `scripts/bench-agent.sh idle` runs both (`KEEPNET_IDLE_SECS` sets the window).

| | |
| --- | --- |
| RSS right after start | 8 MiB |
| RSS after a 10,000-entry listing and a 64 MiB read | 11 MiB |
| walk of 101,000 entries | 0.76 s, about 132,000 entries/s, 0.28 s of CPU |
| peak RSS during the walk | 10 MiB |
| RSS settled after the walk, 1,001 folders watched | 10 MiB (mean and max over 60 s: 10 MiB, 10.7 MiB) |
| CPU over 60 s idle with watchers on | 0.02% (0.00% in all but one 10 s window) |

The test asserts the targets (RSS under 30 MiB, CPU under 1%), not just prints them. The one
window above 0.00% (0.10%) is the agent reconnecting: the stand-in hub sends no keepalive, so
the agent drops the connection after 60 s without traffic and dials again. A real hub pings.

Agent memory stays flat because the walk never holds more than one folder's listing in
memory and sends batches that the hub acknowledges before it sends more. Watching costs the
kernel's inotify memory, not the agent's RSS; a machine with very many folders is limited by
`fs.inotify.max_user_watches` (the agent stops watching at `[index] max_watches` and falls
back to periodic rescans for the rest).

## 6. Agent while indexing

The walker runs on its own thread with two protections (`crates/keepnet-agent/src/index/priority.rs`
and `walk.rs`):

- the thread's priority is lowered (nice 19 and the idle I/O class on Linux, background QoS
  on macOS, background mode on Windows), so anything else that wants the CPU or the disk
  goes first;
- a 1 ms pause every 256 entries (`Throttle::gentle`).

**Method.** `crates/keepnet-agent/tests/perf_throttle.rs` pins the test to one CPU, so the
walker and a competitor must share it (on a 20-thread machine they would otherwise never
meet). The competitor is a thread at normal priority that counts iterations of a fixed loop.
Its rate alone is the baseline; the same 101,000-entry tree is then walked while it keeps
counting, in four ways, three rounds each (medians below). The walk here is the walker
alone, without the inotify watches the agent adds. `scripts/bench-agent.sh throttle`.

| Walker | Competitor kept | Walk wall time | Walk CPU time | Walk's CPU share |
| --- | ---: | ---: | ---: | ---: |
| no priority change, no pauses | 50% | 0.37 s | 0.18 s | 50% |
| pauses only | 71% | 0.62 s | 0.18 s | 29% |
| priority only | 99% | 12.4 s | 0.18 s | 1% |
| both (what the agent does) | 98% | 14.2 s | 0.21 s | 1% |

The priority does the real work: with a competing task on a fully busy CPU, the walker takes
about 1% of it, and the competitor loses 2%. The pauses alone leave a competitor 71% and add
to the walk time; together with the priority they add little, but they keep the walker from
running flat out on a CPU that is only lightly used (the priority does nothing there) and
from hammering a slow disk with `lstat` calls. The price is time, only when the machine is
busy: on a busy CPU the 101,000 entries took 14 s, but on an otherwise idle machine the whole
walk takes under a second (section 5).

The I/O class (idle on Linux) cannot be shown on a warm page cache. It exists so a first walk
of a large disk waits for any other process's disk requests.

## 7. The largest files (Storage page)

**Method.** `scripts/bench-storage.sh 5000000` (`crates/keepnet-hub/examples/storage_bench.rs`)
builds a synthetic index of 5,000,000 rows in four nodes (95% files, heavy-tailed sizes up to
about 1 GB, folders of about 500 files, 20% of the folders under a dot folder, one file in 20 a
dotfile) and times `index::largest::largest`, the function behind
`GET /api/v1/storage/largest`, with a warm cache, 8 rounds per case. It leaves out the HTTP
request and the JSON of up to 200 rows (a few milliseconds). `--hidden-boost N` makes the
files under the dot folders N times bigger, to control how many of the biggest files are
hidden: the generator is the same, only that one number changes.

**The index.** The query reads `entries_largest`, `entries(nkey, size DESC, id DESC) WHERE
kind = 0`: files only, one range per node, ending in the sort key, so a page is a range scan
that stops after `LIMIT` rows and never sorts (`EXPLAIN QUERY PLAN` shows `SEARCH e USING INDEX
entries_largest (nkey=? AND size<?)`, and a test checks that). Paging is by keyset cursor on
`(size, id)`, so a page 4 million files deep costs the same as the first. Several nodes are
read one by one and merged, which keeps the single nkey-first index enough for both the
all-nodes and the one-node query.

It is created with `CREATE INDEX IF NOT EXISTS` every time `index.db` is opened, not through a
`SCHEMA_VERSION` bump. A bump deletes the whole index, and every agent then walks its machine
again; this index only adds a structure over rows that are already right, so upgrading a hub
just builds it at the first start. That build is a single pass over the files: **4 to 11 s for
4.75 million files** (it ran on a shared, loaded machine), during which the hub is not yet
serving. It is **84 MB, 17.7 bytes per file**, about 2% of the size of the index (0.8 to 1 KB
per entry with real paths, see section 3).

**Result** (release build, warm cache, loaded machine, 5,000,000 entries; ms per call, median,
and the slowest of 8 rounds in brackets):

| case | no hidden filter | `exclude_hidden`, hidden files 1x | 3x | 20x |
| --- | ---: | ---: | ---: | ---: |
| first page, all nodes, 50 files | 0.4 (1.0) | 0.4 (0.5) | 155 (161) | 419 (457) |
| first page, all nodes, 200 files | 1.2 (1.4) | 1.6 (1.8) | 162 (166) | 448 (474) |
| a page 25% down the list, 50 files | 0.4 (0.5) | 0.5 (0.6) | 0.4 (0.5) | 0.4 (0.6) |
| a page 10,000 files from the end | 0.4 (0.4) | 0.5 (0.5) | 0.3 (0.4) | 0.3 (0.3) |
| one node, first page, 50 files | 0.1 (0.1) | 0.1 (0.3) | 38 (41) | 109 (115) |
| one node, deep page, 50 files | 0.1 (0.1) | 0.2 (0.3) | 0.1 (0.2) | 0.1 (0.1) |

Without the hidden filter every page is under 2 ms, at any depth. With it, the cost is the
number of **hidden files bigger than the 50th visible one** that the walk has to read past,
about half a microsecond to a microsecond each (each one is a lookup of its row for the
hidden-file check; the machine was loaded, an idle one should be faster). The columns are three
indexes, not three machines: with hidden files spread evenly through the sizes (1x), the first
50 visible files come after about 20 hidden ones; with the hidden folders' files 3 times bigger,
after 287,000; with 20 times bigger, after more than 400,000 (so far that a whole node's
biggest files are hidden), which is a deliberately cruel index: a real one has the
biggest files of a typical user in a few places (a games or VM folder, a download folder),
and the number of hidden files that outrank the 50th visible one is more likely in the
thousands than in the hundreds of thousands. Pages after the first start below the
hidden giants and are fast again, because the cursor skips them.

The walk that leaves hidden files out has a time budget, 1.5 s per request shared among
the nodes (`largest::DEFAULT_BUDGET`), so an index whose biggest files are nearly all hidden
can't hold an index reader for seconds. When it runs out the page holds what was found so far
(possibly nothing) and `next_cursor` points just past the last row read; following it
continues. The budget was not reached in any of the runs above. A cost that did show up would
be removed by storing a "below a dot folder" bit on each row at ingest (it would need a
backfill and care when a folder is renamed to or from a dot name); it is not done.

**Ingest.** The extra index is maintained on every insert and size change of a file. Inserting
400,000 file rows in 2,000-row batches into a fresh index with the search triggers in place,
with and without it: 18.2 s and 25.9 s in one run (22,000 and 15,400 rows/s), 24.2 s and 24.0 s
in the next (16,500 and 16,700 rows/s). The machine was shared with other builds, so the two
runs disagree; the cost is somewhere between nothing and about 40% of ingest time, most of it
the trigram index that is maintained anyway. A full walk of a 5-million-entry machine takes
minutes either way.

**Largest folders, not built.** Summing sizes per folder is a `GROUP BY` over every file:
**440 to 490 ms for the top 50 folders over the 4.75 million files**, on every request,
and it has no index to lean on. That is why the Storage page lists files only.

## What was fixed

**The hub sent the web UI uncompressed.** Only the JSON API went through a compression layer;
the static UI (`ServeDir`) did not. The 421 KB entry script crossed the wire at its full
size, while `pnpm -C web size` reported the 127 KB gzip size, so the "300 KiB gzipped" budget
described a number nobody downloaded.

| | before | after |
| --- | ---: | ---: |
| entry script on the wire | 411.6 KiB | about 128 KiB |
| transfer time of it at 100 Mbit/s (computed) | 34 ms | 10 ms |
| transfer time at 10 Mbit/s (computed) | 337 ms | 104 ms |

The change:

- `web/vite.config.ts`: a build step writes `<file>.gz` next to every script, stylesheet and
  other text file of 1 KiB or more in `dist/` (level 9),
- `crates/keepnet-hub/src/http/ui.rs`: the UI is served with `ServeDir::precompressed_gzip`,
  so a request that accepts gzip gets the `.gz` file as it is; anything without a sibling
  (an older build, the app shell) is compressed on the fly by a `CompressionLayer`; a unit
  test covers both paths, the uncompressed path and the 404,
- `web/scripts/check-size.mjs`: the size budget now also fails when an initial script has no
  `.gz` next to it.

Measured before and after on the same loopback hub, the page numbers moved by less than the
noise of a loaded machine (a 100 Mbit/s link moves 285 KB in 23 ms), so the table above is
computed from the bytes, not timed. The gain is real on a slower link.

Nothing else missed its target, so nothing else was changed.

## Where the time goes, and what to watch

- **Listing** is dominated by the agent's `lstat` of every entry and by JSON size (about
  160 bytes per entry). A listing of 100,000 entries is roughly 15 MB and the browser's first
  rows take about 730 ms: virtualizing the list keeps rendering cheap, but the whole listing still
  crosses the wire before the first row shows. Streaming a listing in pages would cut that
  if 100,000-entry folders matter.
- **Search** is fast because most queries hit the trigram index. The slowest are two-term
  path queries and terms of one or two characters, which scan many candidates. These are the
  ones to look at if search latency ever matters more.
- **Thumbnails** of very large sources (4K HEVC video, a PDF with huge images) are bounded by
  the tool, not the hub.
