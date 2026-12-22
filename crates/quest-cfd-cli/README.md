# Command line for the CFD case catalogue

`quest-cfd-cli` runs the cases of the [`quest-cfd`](../quest-cfd/README.md)
catalogue. Every successful command prints one JSON report. A rejected or failed
request prints a JSON error and returns a nonzero exit status; a command line
that does not parse prints clap's usage message instead.

| Command | Result |
| --- | --- |
| `reference` | Classical RK4 of the complete physical DG system |
| `build` | Configuration generator and global history system |
| `solve` | Bounded whole-state QSVT solve with a physical residual check |
| `estimate` | Tensor and state dimensions, without assembling the case |
| `resource-build` | Constructed encoding and preparation costs of a bounded history |

```sh
cargo run --release -p quest-cfd-cli -- reference --case tgv2d --physical-order 2
cargo run --release -p quest-cfd-cli -- build --case burgers --lift carleman --carleman-order 2
cargo run --release -p quest-cfd-cli -- estimate --case tgv3d --mesh 100
```

`--case` selects the case. The other case flags are `--reynolds`, `--mesh`,
`--cells`, `--physical-order`, `--initial-amplitude`, `--cylinder-sectors` and
`--cylinder-layers`. A flag that the selected case does not take is an error, and
an omitted flag gets the catalogue's default. The catalogue rejects `shedding3d`
for every command, because its outlet and far-field conditions are not
implemented.

`--lift` selects `kvn` (default) or `carleman`.

The `quantum` feature adds `solve --backend quest-cpu` and needs a native QuEST
installation.
