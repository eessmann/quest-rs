"""Scratch Cargo manifests must retain TOML semantics for arbitrary UTF-8 paths."""
import importlib.util
from pathlib import Path
import tempfile
import tomllib
import unittest


def launcher(relative):
    path = Path(__file__).parent / relative / "run.py"
    spec = importlib.util.spec_from_file_location(relative.replace("/", "_"), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ROOT = Path(__file__).resolve().parents[3]


def current_manifests(source):
    """The manifests of every launcher that builds the current tree next to an older one."""
    dependencies = {name: name for name in ["quest", "quest-compile", "quest-polynomial", "quest-qsp", "quest-sys"]}
    return [launcher("mp-solvers").render_manifest(source),
            launcher("static-architecture/numerical").render_manifest(source, "current", "extra"),
            launcher("static-architecture/project").render_manifest(source, "current", dependencies)]


def crate_paths(manifest):
    tables = tomllib.loads(manifest)
    return [Path(dependency["path"])
            for section in ["dependencies", "build-dependencies"]
            for dependency in tables.get(section, {}).values()
            if isinstance(dependency, dict) and "path" in dependency]


class ManifestTests(unittest.TestCase):
    def test_launchers_find_every_crate_of_the_current_tree(self):
        for manifest in current_manifests(ROOT):
            paths = crate_paths(manifest)
            self.assertTrue(paths)
            for path in paths:
                self.assertTrue((path / "Cargo.toml").is_file(), path)

    def test_launchers_find_crates_in_trees_without_domain_folders(self):
        names = {path.name for manifest in current_manifests(ROOT) for path in crate_paths(manifest)}
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch)
            for name in names:
                (source / "crates" / name).mkdir(parents=True)
                (source / "crates" / name / "Cargo.toml").touch()
            for manifest in current_manifests(source):
                for path in crate_paths(manifest):
                    self.assertEqual(path, source / "crates" / path.name)

    def test_paths_and_features_round_trip(self):
        source = Path('/tmp/fixture 😀 with "quotes" and \\backslash')
        qsp = tomllib.loads(launcher("qsp-optimization").render_manifest(source))
        self.assertEqual(qsp["dependencies"]["quest-qsp"], {
            "path": str(source / "crates/quest-qsp"), "features": ["offline-synthesis"]})
        self.assertEqual(qsp["dependencies"]["serde_json"], "1")
        project = tomllib.loads(launcher("static-architecture/project").render_manifest(
            source, "project-performance-current", {"quest": "quest", "quest-compile": "quest-circuit"}))
        self.assertEqual(project["dependencies"]["quest"]["package"], "quest-rs")
        self.assertEqual(project["dependencies"]["quest-compile"]["package"], "quest-circuit")
        self.assertEqual(project["build-dependencies"]["quest-build"]["path"],
                         str(source / "crates/quest-build"))
        numerical = tomllib.loads(launcher("static-architecture/numerical").render_manifest(
            source, "current", "numeric-performance-mp"))
        self.assertEqual(numerical["bin"], [{"name": "numeric-performance-mp", "path": "src/extra.rs"}])
        solvers = tomllib.loads(launcher("mp-solvers").render_manifest(source))
        self.assertEqual(solvers["dependencies"]["quest-qsp"]["features"], ["offline-synthesis"])
        for manifest in [qsp, project, numerical, solvers]:
            self.assertEqual(manifest["workspace"], {})
            self.assertEqual(manifest["package"]["edition"], "2024")
            self.assertEqual(manifest["profile"]["release"]["lto"], "thin")
            if manifest is not qsp:
                self.assertEqual(manifest["dependencies"]["csv"], "1.4")
            for dependency in manifest["dependencies"].values():
                if isinstance(dependency, dict) and "path" in dependency:
                    self.assertTrue(dependency["path"].startswith(str(source)))


if __name__ == "__main__":
    unittest.main()
