# M0 measurements

Machine: M1 Max, 32 GB. Release build. The window has 10,000 pod rows and a YAML editor, and it scrolls for 600 frames.
The data changes every 30 frames. Date: 2026-12-26.

| Engine | Footprint | CPU time of a frame, p50 | p95 | p99 |
|---|---|---|---|---|
| `gpui` 0.3.0 (run 1) | 121 MB | 1.7 ms | 4.4 ms | 5.9 ms |
| `gpui` 0.3.0 (run 2) | 119 MB | 2.7 ms | 4.8 ms | 6.1 ms |
| `gpui-fast` 0.1.24 | 174 MB | 1.3 ms | 2.7 ms | 4.6 ms |

The limits were 150 MB and 8 ms at p95. k8r uses `gpui`, because `gpui-fast` is over the memory limit.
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
so a CPU number from such a run says nothing about k8r.

Freelens 2.2.0 used 556 MB (sum of its five processes) at that time, but with other clusters open.
The two loads are not the same. A comparison on one cluster is not done yet, because a second Freelens would write to the data of the user.
