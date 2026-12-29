# M0 measurements

Machine: M1 Max, 32 GB. Release build. The window has 10,000 pod rows and a YAML editor, and it scrolls for 600 frames.
The data changes every 30 frames. Date: 2026-12-26.

| Engine | Footprint | CPU time of a frame, p50 | p95 | p99 |
|---|---|---|---|---|
| `gpui` 0.3.0 (run 1) | 121 MB | 1.7 ms | 4.4 ms | 5.9 ms |
| `gpui` 0.3.0 (run 2) | 119 MB | 2.7 ms | 4.8 ms | 6.1 ms |
| `gpui-fast` 0.1.24 | 174 MB | 1.3 ms | 2.7 ms | 4.6 ms |

The limits were 150 MB and 8 ms at p95. Rens uses `gpui`, because `gpui-fast` is over the memory limit.
The numbers do not include GPU time. The window was not active, so GPUI held it at 30 frames in a second.

Freelens 2.2.0 on the same machine used about 554 MB (sum of the footprint of its five processes, with real clusters open).
This is not the same load, so compare the two only after M1.

# M1 measurements

Release build with the UI driver, the same machine and date. One kind cluster with 13 pods, the pod list is open.

| State | Footprint | CPU |
|---|---|---|
| Pod list on the screen, 35 s after the start | 78 MB | 0.25 s of CPU time in 25 s |
| The same, window hidden, at 1, 3, 5 and 10 minutes | 50, 50, 51 and 51 MB | see the note |
| Window hidden, the UI driver has no command | 52 MB | 0.00 s in 30 s |

During a `wait` command the UI driver draws a frame each 16 ms in a hidden window. That alone takes about 10 % of a core,
so a CPU number from such a run says nothing about Rens.

Freelens 2.2.0 used 556 MB (sum of its five processes) at that time, but with other clusters open.
The two loads are not the same. A comparison on one cluster is not done yet, because a second Freelens would write to the data of the user.

# M2 measurements

Release build with the UI driver, the same machine. One pod prints 5,000 log lines in a second. Date: 2026-12-27.

| State | Footprint |
|---|---|
| Pod list on the screen | 50 MB |
| Log tab with 100,000 lines (the limit), new lines arrive | 77 MB |
| The same, peak during a search that matches each line | 132 MB |
| The same, 3 s after the search | 104 MB |

While the lines arrive, a mouse move takes about 4 ms and a typed character in the search field 9 to 16 ms.
CPU time is 0.6 s in 5 s, with the UI driver, which adds about 10 % of a core.

# M3 measurements

Release build with the UI driver, the same machine and the same kind cluster. The Cluster overview is on the screen with its charts and rings. Date: 2026-12-27.

| Time after the start | Footprint |
|---|---|
| 30 s | 81 MB |
| 60 s | 80 MB |
| 180 s | 81 MB |
| 300 s | 81 MB |
| 600 s | 81 MB |
| 635 s, after the user left the page | 81 MB |

CPU time is 7.4 s in 600 s, with the UI driver.

# M4 measurements

Release build with the UI driver, the same machine and the same kind cluster. Three repositories with 51 charts. Date: 2026-12-27.

| State | Footprint |
|---|---|
| Charts page with icons, 10 s after the start | 104 MB |
| After the dialog with 6,600 public repositories | 109 MB |
| Panel of kube-prometheus-stack with its README | 111 MB |

CPU time is 1.3 s in 38 s.
With 55 real index files (64,758 versions, 837 charts, all repositories offline) the peak is 153 MB and the footprint after 24 s is 115 MB.
The peak was 211 MB before the number of files that are read at the same time was limited to 3.

A separate program read 55 real index files with 64,758 versions one after another. It took 1.6 s, and the slowest file took 0.58 s.

# M5 measurements

Release build with the UI driver, the same machine and the same kind cluster with 30 pods. Date: 2026-12-27.
One run visits the pages one after another.

| State | Footprint | CPU time from the start |
|---|---|---|
| Pod list, 20 s | 89 MB | 0.59 s |
| Panel of a node with charts and its pods | 92 MB | 1.04 s |
| Cluster overview with charts | 92 MB | 1.39 s |

`Rens.app` has 33 MB and `Rens.dmg` has 15 MB. Freelens 2.2.0 has 587 MB on the disk.
The memory of Freelens on the same cluster is still not measured.

# Time to open a list

3,030 pods with 10 kB of JSON each, release build of `rens-core`. The slow connection adds 40 ms in each direction and has 50 Mbit/s. Date: 2026-12-27.

| Case | Before | After |
|---|---|---|
| First rows, local cluster | 0.39 s | 0.06 to 0.07 s |
| First rows, slow connection | 1.01 s | 0.15 to 0.16 s |
| All rows, slow connection | 1.01 s | 0.99 s |

A list that was open before, or that Rens read after the connection, is on the screen at once. Its rows are old until the cluster answers.
The footprint with the pod list is 78 MB, and it was 72 MB. The peak is 108 MB in both cases.

# CPU at rest and a lost connection

Release build with the UI driver and an open list of 30 pods. No driver command runs during a measurement. Date: 2026-12-27.

| Case | CPU time | Part of one core |
|---|---|---|
| The window is visible | 0.15 s in 18 s | 0.8 % |
| The window is hidden with cmd-h | 0.01 s in 12 s | 0.1 % |
| No server, Rens tries to connect | 0.08 s in 14 s | 0.6 % |

Rens checks the connection each 10 s, and each 60 s for a cluster that is not on the screen. It waits 10 s for the answer.
The tries to connect again start after 2, 5, 10, 20 and then 30 s.
After the connection came back, a port-forward answered after 3 to 5 s. The server went away at four different moments of the check period.
A program that gets the credentials runs only once at a time. It does not run while the API server cannot be reached.

# One changed row in a long list

`rens --bench`, release build, the mean of 100 changes. Date: 2026-12-27.
Before, Rens sorted the full list after each update. Now it moves only the changed rows.

| Rows in the list | Before | After |
|---|---|---|
| 10,000 | 6.9 ms | 0.005 ms |
| 30,000 | 30.6 ms | 0.013 ms |

The full sort still runs for a new list, for another column or search text, for the compact list of events and for an update of more than 1,000 rows.

# A sort does not hold the UI

`rens --bench`, release build, the versions before and after one by one. Date: 2026-12-29.
A list of more than 2,000 rows is now sorted and searched in the background. Until the end, the screen keeps the old rows.

| Time | Before | After |
|---|---|---|
| UI thread, new values for all 10,000 rows | 16.7 to 19.2 ms | 0.9 to 1.3 ms |
| UI thread, the first list of 50,000 rows | not measured | 4.1 to 5.4 ms |
| Background, sort of 10,000 rows | none | 7 to 7.5 ms |
| Background, sort of 50,000 rows | none | 53 to 55 ms |
| UI thread, a new number in each of 10,000 rows | 2.8 to 3.3 ms | 0.14 ms |
| UI thread, a new number in each of 50,000 rows | 19 to 21 ms | 0.45 ms |
| Background, a new number in each of 50,000 rows and a sort | none | 108 ms |
| CPU time of a frame, p95 | 2.5 to 5.7 ms | 2.2 to 6.0 ms |

Other programs used the processor during these runs. The time of a frame follows that load, and the two versions do not differ.
The window drew 30 frames in a second, so these numbers do not show that 120 frames are possible.

# mimalloc 3.7.3

A program with `rens-core` opened and closed a list of 5,000 pods with 10 kB of JSON each, five times. Then it waited 30 s.
The API server was a different process. Machines: `ubuntu-24.04`, `macos-15` and `windows-2025` of GitHub Actions. Date: 2026-12-29.
Each number is the median of five runs. Compare only the lines of one table, because the speed of the machines is different.
The memory is the resident memory on Linux, the footprint on macOS and the private memory on Windows.

Linux. "Collect" is a call of `mi_collect(false)` each 10 s.

| Allocator | Start | First list open | Fifth list open | After 30 s at rest | Time to open the list | CPU time |
|---|---|---|---|---|---|---|
| mimalloc 3.3.2 (crate 0.1.52), before | 12.2 MB | 45.1 MB | 50.4 MB | 44.1 MB | 606 ms | 1.5 s |
| mimalloc 3.3.2 with collect | 12.4 MB | 40.0 MB | 41.0 MB | 37.2 MB | 601 ms | 1.5 s |
| mimalloc 3.7.3 | 13.1 MB | 67.9 MB | 62.9 MB | 63.1 MB | 601 ms | 1.5 s |
| mimalloc 3.7.3 with collect, now | 13.3 MB | 69.4 MB | 62.2 MB | 30.7 MB | 599 ms | 1.5 s |

In a different run on Linux, the system allocator had 158.8 MB after the rest.
With `MIMALLOC_PURGE_DELAY=0`, mimalloc 3.7.3 had 21.8 MB, but the list opened in 935 ms and not in 757 ms.

macOS and Windows, without collect.

| System | Allocator | Start | First list open | Fifth list open | After 30 s at rest | Time to open the list | CPU time |
|---|---|---|---|---|---|---|---|
| macOS | system | 3.4 MB | 20.7 MB | 17.2 MB | 15.4 MB | 661 ms | 2.0 s |
| macOS | mimalloc 3.7.3 | 5.4 MB | 62.9 MB | 54.8 MB | 54.1 MB | 509 ms | 1.8 s |
| Windows | system | 2.2 MB | 16.3 MB | 18.6 MB | 6.8 MB | 745 ms | 2.9 s |
| Windows | mimalloc 3.7.3 | 15.3 MB | 69.4 MB | 58.9 MB | 58.7 MB | 503 ms | 1.6 s |

Linux uses mimalloc 3.7.3 with collect. macOS and Windows keep the system allocator, because mimalloc takes 38 to 53 MB more there with an open list.
On Linux, the new version takes 24 MB more than the old one with the first open list and 12 MB more with the fifth one. After the rest, it takes 13 MB less.
