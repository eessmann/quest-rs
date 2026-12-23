# Command line for the CFD case catalogue and its lifts

`quest-cfd-cli` runs the cases of the [`quest-cfd`](../quest-cfd/README.md)
catalogue. Every successful command prints one JSON report. A rejected or failed
request prints a JSON error and returns a nonzero exit status; a command line
that does not parse prints clap's usage message instead.

| Command | Result |
| --- | --- |
| `reference` | Classical RK4 of the complete physical DG system, and with `--lift` the lifted reference beside it |
| `build` | A lift's stored global history system |
| `solve` | Bounded whole-state QSVT solve with a physical residual check |
| `estimate` | A lift's state dimensions, without assembling the case |
| `resource-build` | Constructed encoding and preparation costs of a bounded history |

```sh
cargo run --release -p quest-cfd-cli -- reference --case tgv2d --physical-order 2
cargo run --release -p quest-cfd-cli -- reference --case burgers --lift carleman --carleman-order 3
cargo run --release -p quest-cfd-cli -- build --case burgers --lift carleman --carleman-order 2
cargo run --release -p quest-cfd-cli -- estimate --case tgv3d --mesh 100
```

`--case` selects the case. The other case flags are `--reynolds`, `--mesh`,
`--cells`, `--physical-order`, `--initial-amplitude`, `--cylinder-sectors` and
`--cylinder-layers`. A flag that the selected case does not take is an error, and
an omitted flag gets the catalogue's default. The catalogue rejects `shedding3d`
for every command, because its outlet and far-field conditions are not
implemented.

`--lift` selects `kvn` (default) or `carleman`. A lift flag that the lift or its
initial ensemble does not take is an error too:

| Flags | Taken by |
| --- | --- |
| `--ensemble` (`point` or `sampled`), `--center` | both lifts; `kvn` takes only `sampled`, its default |
| `--configuration-extent` (1), `--configuration-cells` (2), `--configuration-order` (1), `--regularization-width` (1.2) | a sampled ensemble |
| `--carleman-order` (4), `--carleman-scale` | `carleman` |
| `--certify-carleman` | `carleman` with a point, without `--carleman-scale` |

`reference` takes no lift flag unless `--lift` is given. The horizon and the slab
count default to 0.1 and 2 for a one-dimensional case, and to 0.01 and 1 for any
other. A point at rest without forcing has nothing to build: `build`, `solve` and
`resource-build` report the status `exact-zero-trajectory` for it.

The `quantum` feature adds `solve --backend quest-cpu` and needs a native QuEST
installation.
