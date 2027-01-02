# goatd from C and C++

<p align="center">
  <a href="https://github.com/Tractables/goatd"><img
     src="https://raw.githubusercontent.com/Tractables/goatd/main/docs/logo.png"
     alt="goatd logo" width="280"></a>
</p>

<p align="center">
  <a href="https://github.com/Tractables/goatd/releases/latest"><img
     src="https://img.shields.io/github/v/release/Tractables/goatd"
     alt="GitHub release"></a>
  <a href="https://github.com/Tractables/goatd/actions/workflows/c-bindings.yml"><img
     src="https://github.com/Tractables/goatd/actions/workflows/c-bindings.yml/badge.svg"
     alt="C bindings"></a>
  <a href="https://github.com/Tractables/goatd/blob/main/bindings/c/include/goatd.h"><img
     src="https://img.shields.io/badge/API-C%20%2F%20C%2B%2B-blue"
     alt="C and C++ API"></a>
  <a href="https://github.com/Tractables/goatd/blob/main/LICENSE"><img
     src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"
     alt="License: Apache-2.0"></a>
</p>

A C ABI over the goatd library: a graph goes in as a vertex count and a flat
edge array, and a tree decomposition comes out as bag offsets, a concatenated
vertex array, and the edges between bags. Five of the command line's orders,
with its budgets, seeds and refinement.

**The ABI is unstable before 1.0.** Struct layouts, status codes and
signatures can change in any release. Build against the version you ship with
and check `goatd_version()` at run time.

This is a separate crate with its own `Cargo.toml`. It builds the `goatd`
sources beside it and carries the same version, which `goatd_version()`
reports.

## Install from a release

Each GitHub release attaches a `goatd-c-<tag>-<target>` archive
(`.tar.gz` on Linux and macOS, `.zip` on Windows) for each of
`x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, and
`x86_64-pc-windows-msvc`. No Rust toolchain is needed to use one: it holds
this header, the shared and static library, `LICENSE`, `THIRD-PARTY.md`, and
`NATIVE-STATIC-LIBS.txt`, the system libraries a static link needs on that
platform (see Linking below).

## Building

```sh
cargo build --release --manifest-path bindings/c/Cargo.toml
```

The first build compiles goatd's vendored C++ FlowCutter with the platform's
own compiler; [docs/building.md](../../docs/building.md) covers the compiler
it looks for. Everything lands in `bindings/c/target/release`:

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| shared | `libgoatd_c.so` | `libgoatd_c.dylib` | `goatd_c.dll`, `goatd_c.dll.lib` |
| static | `libgoatd_c.a` | `libgoatd_c.a` | `goatd_c.lib` |

The header is `bindings/c/include/goatd.h`.

## Linking

The shared library needs no other library at link time; the C++ runtime is
already linked into it. Link it by name, so the program records
`libgoatd_c.so` rather than the path it was linked from, and tell the loader
where to find it, with an rpath as here or with `LD_LIBRARY_PATH`:

```sh
cc -Ibindings/c/include prog.c -Lbindings/c/target/release -lgoatd_c \
   -Wl,-rpath,"$PWD/bindings/c/target/release" -o prog
```

A static link is different: FlowCutter is C++, so the final link has to pull
in the C++ runtime and the system libraries Rust's standard library uses.
`-lstdc++` on Linux, `-lc++` on macOS, and on Windows the MSVC C++ runtime,
which `link.exe` resolves on its own. The exact list for a toolchain comes
from rustc:

```sh
cargo rustc --release --manifest-path bindings/c/Cargo.toml -- \
    --print native-static-libs
```

which on Linux prints something like `-lgcc_s -lutil -lrt -lpthread -lm -ldl
-lc -lstdc++`. Pass that after the archive:

```sh
cc -Ibindings/c/include prog.c bindings/c/target/release/libgoatd_c.a \
   -lstdc++ -lm -lpthread -ldl -o prog
```

On Windows, compile with `/MD`: Rust and the vendored C++ both use the dynamic
CRT, and mixing it with the static one fails at link time.

`goatd-c.pc.in` is a pkg-config template. Fill in the three placeholders when
installing, taking `@LIBS_PRIVATE@` from `NATIVE-STATIC-LIBS.txt` or the
`native-static-libs` line above:

```sh
sed -e 's|@PREFIX@|/usr/local|' \
    -e 's|@VERSION@|<version>|' \
    -e 's|@LIBS_PRIVATE@|<native-static-libs>|' \
    bindings/c/goatd-c.pc.in > /usr/local/lib/pkgconfig/goatd-c.pc
```

## Use the API

`example/example.c` builds a graph whose width is known, decomposes it three
ways, checks the bags against the graph, and frees the result. CI compiles and
runs it against both the shared and static libraries on Linux, macOS and
Windows.

```c
GoatdOptions options = goatd_options_default();
options.order = GOATD_ORDER_PORTFOLIO;
options.budget_ms = 1000;

GoatdDecomposition td;
if (goatd_decompose(num_vertices, edges, num_edges, &options, &td) != GOATD_OK) {
    fprintf(stderr, "%s\n", goatd_last_error_message());
    return 1;
}
for (size_t bag = 0; bag < td.num_bags; bag++) {
    for (size_t i = td.bag_offsets[bag]; i < td.bag_offsets[bag + 1]; i++) {
        use(td.bag_vertices[i]);
    }
}
goatd_decomposition_free(&td);
```

The caller owns the three arrays inside `GoatdDecomposition` and releases them
all with `goatd_decomposition_free`; it owns the struct itself, which goatd
only writes into. Nothing else the API returns is owned by the caller:
`goatd_version()` is static, and the string from
`goatd_last_error_message()` belongs to goatd and lives until the next call on
that thread.

`GoatdDecomposition` reports `treewidth` (largest bag size minus one),
`max_separator` (most vertices two adjacent bags share), and `bag_mass`
(`log2` of the sum over bags of `2^(bag size)`, scaled by the largest bag so
large bags do not overflow). The sum of all bag sizes (`total_bag_size`) is
`td.bag_offsets[td.num_bags]`.

`goatd_validate(num_vertices, edges, num_edges, &td)` checks any
`GoatdDecomposition` — produced by `goatd_decompose` or built by the caller —
for valid bag contents, an acyclic bag tree, vertex and edge coverage, and
the running intersection property. It returns `GOATD_OK`,
`GOATD_ERROR_INVALID_DECOMPOSITION` (with the first violation in
`goatd_last_error_message()`), or `GOATD_ERROR_INVALID_INPUT` for malformed
arrays. It reads only the arrays and ignores `treewidth`, `max_separator`,
and `bag_mass`; caller-allocated arrays remain the caller's to free.

An option the chosen order cannot act on, such as a step budget with an
elimination order, is an error naming both. `refine` is refused after a
portfolio with a `budget_ms`, which ends on a FlowCutter candidate of its own.

For the elimination orders and the portfolio `budget_ms` is a soft budget and a
hard cutoff at twice it ends the construction, so such a call can take about
twice `budget_ms`, and `refine` gets its own `budget_ms` on top of that.

goatd is single-threaded. Each thread may call it independently, on its own
graph; error messages are recorded per thread.

## Regenerate the header

`include/goatd.h` is generated from `src/lib.rs` by
[cbindgen](https://github.com/mozilla/cbindgen) and committed. CI regenerates
it and fails if the committed copy has drifted, so change `src/lib.rs` and
then:

```sh
cargo install cbindgen --version 0.29.0 --locked
cbindgen --config bindings/c/cbindgen.toml --crate goatd-c \
         --output bindings/c/include/goatd.h bindings/c
```
