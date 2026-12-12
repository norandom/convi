// Continuous integration for convi: test, lint, dependency audit, and the
// cross-platform release build matrix (tasks.md tasks 7.1–7.3).
//
// Every function takes the repository source directory (defaults to the
// caller's current directory) and runs cargo inside a pinned Rust container,
// so a developer can run the whole pipeline locally with `dagger call`:
//
//	dagger call -m ./ci ci            # test + clippy + audit + build
//	dagger call -m ./ci test
//	dagger call -m ./ci clippy
//	dagger call -m ./ci audit
//	dagger call -m ./ci build export --path=dist/
//
// The build matrix produces one self-contained binary per target under
// dist/<target>/convi[.exe] (requirements.md §6.1–6.3).

package main

import (
	"context"
	"fmt"
	"strings"

	"dagger/convi-ci/internal/dagger"
)

// rustImage pins the toolchain container for test/lint/audit. It matches the
// `channel` of rust-toolchain.toml; if the two drift, rustup inside the
// container would fetch the pinned channel instead (slower but still correct).
const rustImage = "rust:1.100.0"

// zigImage provides zig plus cargo-zigbuild, the cross-linker for the
// darwin/windows/musl targets (design.md, "CI").
const zigImage = "ghcr.io/rust-cross/cargo-zigbuild:latest"

// defaultTargets is the release matrix of requirements.md §6.2: Linux
// x86_64 (statically linked musl), macOS on Apple Silicon and Intel, and
// Windows x86_64.
var defaultTargets = []string{
	"x86_64-unknown-linux-musl",
	"aarch64-apple-darwin",
	"x86_64-apple-darwin",
	"x86_64-pc-windows-gnu",
}

type ConviCi struct{}

// Test runs the crate's full test suite (unit, fixture-probe, CLI, audit,
// MP3 and MP4 integration tests) in the pinned Rust container.
func (m *ConviCi) Test(
	ctx context.Context,
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (string, error) {
	return m.rust(source).
		WithExec([]string{"cargo", "test", "--locked"}).
		Stdout(ctx)
}

// Clippy runs clippy over every target with warnings promoted to errors.
func (m *ConviCi) Clippy(
	ctx context.Context,
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (string, error) {
	return m.rust(source).
		WithExec([]string{"rustup", "component", "add", "clippy"}).
		WithExec([]string{"cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"}).
		Stdout(ctx)
}

// Audit fails when `cargo tree` lists ffmpeg/libav*/GStreamer/LAME-family
// crates, native -sys bindings, or known native media libraries
// (requirements.md §6.4). It runs on the Linux container tree, where the
// script's deliberately over-strict -sys rule has no Windows-only false
// positive (tasks.md implementation note).
func (m *ConviCi) Audit(
	ctx context.Context,
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (string, error) {
	return m.rust(source).
		WithExec([]string{"sh", "scripts/audit_deps.sh"}).
		Stdout(ctx)
}

// Build cross-compiles the release matrix and returns a directory holding
// <target>/convi[.exe] for every target, so
// `dagger call -m ./ci build export --path=dist/` lands them under
// dist/<target>/.
func (m *ConviCi) Build(
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (*dagger.Directory, error) {
	dist := dag.Directory()
	for _, target := range defaultTargets {
		dist = dist.WithFile(target+"/"+binaryName(target), m.buildBinary(source, target))
	}
	return dist, nil
}

// BuildTarget cross-compiles exactly one matrix target and returns the
// executable — the per-target form of Build for CI runners, where building
// the whole matrix in one container exhausts the runner's disk (four
// toolchains plus four build trees at once).
func (m *ConviCi) BuildTarget(
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
	target string,
) (*dagger.File, error) {
	for _, supported := range defaultTargets {
		if target == supported {
			return m.buildBinary(source, target), nil
		}
	}
	return nil, fmt.Errorf("unknown target %q: expected one of %s", target, strings.Join(defaultTargets, ", "))
}

// Release builds the matrix and renames the binaries to their release asset
// names — convi-<target>[.exe] — next to a SHA256SUMS file that install.sh and
// install.ps1 verify against. That is the exact shape
// `gh release create` publishes and the installers download:
//
//	dagger call -m ./ci release export --path=dist/release
//	gh release create v0.1.0 dist/release/* --generate-notes
func (m *ConviCi) Release(
	ctx context.Context,
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (*dagger.Directory, error) {
	out := dag.Directory()
	for _, target := range defaultTargets {
		out = out.WithFile("convi-"+target+exeSuffix(target), m.buildBinary(source, target))
	}
	// The digests are computed in the container: file contents read back
	// through the API are strings, which do not survive a binary round trip.
	sums := dag.Container().
		From(rustImage).
		WithMountedDirectory("/rel", out).
		WithWorkdir("/rel").
		WithExec([]string{"sh", "-c", "sha256sum convi-* > /tmp/SHA256SUMS"}).
		File("/tmp/SHA256SUMS")
	return out.WithFile("SHA256SUMS", sums), nil
}

// Ci is the whole pipeline in one call: test, clippy, audit, then the
// release build matrix. It returns the dist directory of Build.
func (m *ConviCi) Ci(
	ctx context.Context,
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) (*dagger.Directory, error) {
	if _, err := m.Test(ctx, source); err != nil {
		return nil, fmt.Errorf("test: %w", err)
	}
	if _, err := m.Clippy(ctx, source); err != nil {
		return nil, fmt.Errorf("clippy: %w", err)
	}
	if _, err := m.Audit(ctx, source); err != nil {
		return nil, fmt.Errorf("audit: %w", err)
	}
	return m.Build(source)
}

// clean drops host build artifacts (`target/`, `dist/`) from the source so a
// local `dagger call` uploads the repository, not a multi-gigabyte build tree
// (a stale host tree must never leak into a CI build either).
func clean(source *dagger.Directory) *dagger.Directory {
	return source.WithoutDirectory("target").WithoutDirectory("dist")
}

// rust returns the source mounted in the pinned toolchain container, with
// the cargo registry cached across runs.
func (m *ConviCi) rust(
	// +optional
	// +defaultPath="/"
	source *dagger.Directory,
) *dagger.Container {
	return dag.Container().
		From(rustImage).
		WithMountedDirectory("/src", clean(source)).
		WithWorkdir("/src").
		WithMountedCache("/usr/local/cargo/registry", dag.CacheVolume("cargo-registry")).
		WithEnvVariable("CARGO_TERM_COLOR", "always")
}

// buildBinary cross-compiles one target with cargo-zigbuild and returns the
// resulting executable as a file.
//
// RUSTUP_HOME and CARGO_HOME are redirected to cache volumes so the pinned
// toolchain and the crate registry survive between runs; the rustup cache is
// per target because the four targets build concurrently.
func (m *ConviCi) buildBinary(source *dagger.Directory, target string) *dagger.File {
	return dag.Container().
		From(zigImage).
		WithMountedDirectory("/src", clean(source)).
		WithWorkdir("/src").
		WithEnvVariable("CARGO_TERM_COLOR", "always").
		WithEnvVariable("RUSTUP_HOME", "/cache/rustup").
		WithMountedCache("/cache/rustup", dag.CacheVolume("rustup-"+target)).
		WithEnvVariable("CARGO_HOME", "/cache/cargo").
		WithMountedCache("/cache/cargo", dag.CacheVolume("cargo")).
		WithExec([]string{"rustup", "target", "add", target}).
		WithExec([]string{"cargo", "zigbuild", "--locked", "--release", "--target", target}).
		File("/src/target/" + target + "/release/" + binaryName(target))
}

// binaryName is the executable name cargo produces for target: the Windows
// targets carry the .exe suffix, every other target does not.
func binaryName(target string) string {
	return "convi" + exeSuffix(target)
}

// exeSuffix is the platform's executable suffix: ".exe" for the Windows
// targets, empty everywhere else.
func exeSuffix(target string) string {
	if strings.Contains(target, "windows") {
		return ".exe"
	}
	return ""
}
