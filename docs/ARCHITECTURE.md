# Architecture

Status: planned (M1 builds it) · Details: [DESIGN.md](DESIGN.md) · Interactive
version: [architecture/index.html](architecture/index.html) (D3, open locally)

Three views, each drawn twice below, as ASCII and as Mermaid:

1. [System context](#1-system-context): where the module sits.
2. [Module components](#2-module-components): the planned crate layout.
3. [Untrusted payloads](#3-untrusted-payloads): how every external payload
   is checked (DESIGN §8).

Colors in the Mermaid and D3 versions: **blue** is module code, **orange** is
an engine, **aqua** is payload validation, and gray is outside the module.

## 1. System context

The module is loaded into Valkey 9.0 or later. Applications talk to it with
`RB.*` commands and exchange bitmaps with any Roaring library in the portable
formats. Persistence, replication and atomic slot migration go through the
type's callbacks, so they work like any other key.

```
  Applications: any Roaring library (C, Java, Go, Python, Rust)
                               |
                               |  RB.* commands
                               |  PORTABLE / PORTABLE64 payloads
                               v
  +------------------------------------------------------------+
  | Valkey server 9.0+                                         |
  |  +------------------------------------------------------+  |
  |  | rbitmap module (Rust cdylib)        type: rb-bitmap  |  |
  |  | RB.SETBIT  RB.GETBIT  RB.BITCOUNT  RB.BITPOS RB.INFO |  |
  |  | RB.BITOP   RB.IMPORT  RB.EXPORT    RB.CONVERT        |  |
  |  +------------------------------------------------------+  |
  +------+--------------+---------------+---------------+------+
         |              |               |               :
    save, load,     replicate      atomic slot     RB.EXPORT ->
    rewrite         verbatim       migration       BITIMPORT
         v              v               v               v
  +-----------+  +------------+  +-------------+  +-------------+
  | RDB / AOF |  |  Replicas  |  |   Cluster   |  | Core bitmap |
  |           |  |            |  |    nodes    |  | type, 32-bit|
  +-----------+  +------------+  +-------------+  +-------------+
                                                   if PR 5344 lands
```

```mermaid
flowchart TB
  apps["Applications<br/>any Roaring library: C, Java, Go, Python, Rust"]
  subgraph server["Valkey server 9.0+"]
    mod["rbitmap module (Rust cdylib)<br/>type rb-bitmap, RB.* commands"]
  end
  rdb["RDB / AOF"]
  rep["Replicas"]
  cl["Cluster nodes"]
  core["Core bitmap type, 32-bit<br/>if PR 5344 lands"]
  apps -- "RB.* commands<br/>PORTABLE / PORTABLE64 payloads" --> mod
  server -- "save, load, rewrite" --> rdb
  server -- "replicate verbatim" --> rep
  server -- "atomic slot migration" --> cl
  mod -. "RB.EXPORT → BITIMPORT" .-> core
  classDef module stroke:#257de0,stroke-width:2px
  classDef ext stroke:#9c9c9c,stroke-width:1px
  class mod module
  class apps,rdb,rep,cl,core ext
  style server fill:none,stroke:#9c9c9c,stroke-width:1px
```

## 2. Module components

Planned layout of the crate (DESIGN §3). Only `engine/` knows which engine is
compiled in. `codec.rs` sits between every external payload and the engine.
Every allocation goes through `ValkeyAlloc`, so `INFO memory` and `maxmemory`
stay exact.

```
                        Valkey server (module API)
        |                         |                          |
      OnLoad                RB.* commands             type callbacks
        v                         v                          v
  +-----------+   +-----------------------------+   +-------------------+
  | lib.rs    |   | commands/*                  |   | datatype.rs       |
  | register, |   | parse > validate > mutate > |   | rb-bitmap: RDB,   |
  | version,  |   | reply > replicate > notify  |   | AOF rewrite, copy |
  | configs,  |   +----+----------+---------+---+   | free, digest, ... |
  | metrics   |        |          |         |       +---------+---------+
  +-----+-----+        v          v         |                 |
        |        +---------+ +----------+   +--------+        |
        |        | args.rs | | value.rs |            v        v
        |        +---------+ | RbValue  |       +-------------------+
        |                    | bits,len |       | codec.rs          |
        |                    +----+-----+       | envelope walk,    |
        |                         |             | PORTABLE(64)      |
        |                         v             +---------+---------+
        |                 +----------------+              |
        |                 | engine/        |<-------------+
        |                 | RoaringEngine  |
        |                 +---+--------+---+
        |                     |        |
        |                     v        v
        |      +---------------+     +----------------+
        |      | croaring.rs   |     | roaring_rs.rs  |
        |      | C: Bitmap64   |     | Rust: Treemap  |
        |      +-------+-------+     +--------+-------+
        |              |                      |
        v              v                      v
  +----------------------------------------------------------------------+
  | ValkeyAlloc (+ aligned allocator for CRoaring)  ->  server zmalloc   |
  +----------------------------------------------------------------------+
```

```mermaid
flowchart TB
  server["Valkey server (module API)"]
  lib["lib.rs<br/>registration, version check, configs, metrics"]
  cmd["commands/*<br/>parse → validate → mutate → reply → replicate → notify"]
  dt["datatype.rs<br/>rb-bitmap: RDB, AOF rewrite, copy, free, digest, defrag"]
  args["args.rs<br/>offsets, ranges, BYTE | BIT"]
  val["value.rs<br/>RbValue { bits, len }"]
  codec["codec.rs<br/>envelope walk, PORTABLE / PORTABLE64"]
  eng["engine/<br/>RoaringEngine trait"]
  cr["engine/croaring.rs<br/>C: CRoaring Bitmap64"]
  rr["engine/roaring_rs.rs<br/>Rust: RoaringTreemap"]
  alloc["ValkeyAlloc + aligned allocator for CRoaring<br/>→ server zmalloc"]
  server -- OnLoad --> lib
  server -- "RB.* commands" --> cmd
  server -- "type callbacks" --> dt
  cmd --> args
  cmd --> val
  cmd -- "RB.IMPORT / RB.EXPORT" --> codec
  dt -- "RDB, AOF, RESTORE" --> codec
  val -- "bits" --> eng
  codec -- "bounded deserialize" --> eng
  eng -- "feature engine-croaring" --> cr
  eng -- "feature engine-roaring" --> rr
  lib -- "installs" --> alloc
  lib ~~~ args
  cr --> alloc
  rr --> alloc
  classDef module stroke:#257de0,stroke-width:2px
  classDef engine stroke:#f47230,stroke-width:2px
  classDef check stroke:#00b894,stroke-width:2px
  classDef ext stroke:#9c9c9c,stroke-width:1px
  class lib,cmd,dt,args,val module
  class eng,cr,rr engine
  class codec check
  class server,alloc ext
```

## 3. Untrusted payloads

Every payload from outside the process goes through the same four steps,
always, whatever `sanitize-dump-payload` is set to (DESIGN §8). The first
step doesn't depend on the engine and decides what is accepted, so both
engines accept exactly the same payloads (M0: no disagreement in 3M mutated
payloads).

```
  RB.IMPORT | RDB load, RESTORE, full sync | AOF replay | slot migration
                              |
                              v
  +--------------------------------------------------------+
  | 1. Envelope walk (engine-independent, no allocation)   |---+
  |    exact size, strictly increasing keys and values,    |   |
  |    bitset popcounts, valid runs                        |   |
  +---------------------------+----------------------------+   |
                              v                                |
  +--------------------------------------------------------+   |
  | 2. Bounded deserialize (engine)                        |---+
  |    CRoaring *_safe + validate | roaring-rs checked     |   |
  +---------------------------+----------------------------+   |
                              v                                |
  +--------------------------------------------------------+   |
  | 3. Domain: max < 2^63, and max < len * 8 if LEN given  |---+
  +---------------------------+----------------------------+   |
                              v                                | reject
  +--------------------------------------------------------+   |
  | 4. Normalize: drop empty buckets, convert > 2047 runs  |   |
  +---------------------------+----------------------------+   |
                              v                                v
                    RbValue { bits, len }        ERR invalid Roaring bitmap
                                                 payload (key unchanged),
                                                 or a load error
```

```mermaid
flowchart LR
  src["RB.IMPORT<br/>RDB load, RESTORE, full sync<br/>AOF replay<br/>atomic slot migration"]
  s1["1. Envelope walk<br/>exact size, ordering,<br/>popcounts, runs"]
  s2["2. Bounded deserialize<br/>CRoaring _safe + validate<br/>or roaring-rs checked"]
  s3["3. Domain<br/>max < 2^63<br/>max < len × 8"]
  s4["4. Normalize<br/>drop empty buckets<br/>convert > 2047 runs"]
  out["RbValue { bits, len }"]
  rej["ERR invalid Roaring bitmap payload<br/>or a load error"]
  src --> s1 --> s2 --> s3 --> s4 --> out
  s1 -. reject .-> rej
  s2 -. reject .-> rej
  s3 -. reject .-> rej
  classDef check stroke:#00b894,stroke-width:2px
  classDef engine stroke:#f47230,stroke-width:2px
  classDef module stroke:#257de0,stroke-width:2px
  classDef ext stroke:#9c9c9c,stroke-width:1px
  class s1,s3,s4 check
  class s2 engine
  class out module
  class src,rej ext
```
