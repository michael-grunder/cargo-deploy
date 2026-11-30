# AGENTS.md

## Project Overview

cargo-ssh-deploy is a Cargo custom subcommand for building and deploying
Rust binaries across multiple machines over SSH.

The project prioritizes correctness, reliability, performance,
simplicity, and maintainability.

Consult the project specification for functional requirements. This
document defines engineering standards and expectations that apply
throughout the codebase.

## General Engineering Principles

- Write clean, idiomatic, maintainable Rust.
- Prefer simple solutions over unnecessarily clever ones.
- Favor correctness first, then simplicity, then performance.
- Avoid unnecessary abstractions, dependencies, and indirection.
- Do not introduce speculative functionality.
- Keep modules focused and responsibilities clearly defined.
- Prefer composition over inheritance-like patterns.
- Follow existing project conventions unless there is a compelling
  reason to change them.
- Address root causes rather than masking symptoms.
- Do not silently change unrelated behavior.
- Do not leave incomplete implementations, placeholders, or TODOs
  unless explicitly requested.
- Consider failure modes as part of the initial design, not as an
  afterthought.

## Rust Idioms and Type System

Make effective use of Rust's rich type system. Prefer designs that
make invalid states unrepresentable and allow the compiler to enforce
invariants.

- Use enums to represent mutually exclusive states.
- Use structs to represent related data and enforce invariants.
- Use newtypes where they provide meaningful type safety.
- Use traits to express shared behavior and meaningful contracts.
- Prefer static dispatch unless dynamic dispatch provides a clear
  benefit.
- Use generics where they eliminate genuine duplication.
- Avoid generic abstractions that exist only for hypothetical future
  requirements.
- Use ownership, borrowing, and lifetimes deliberately.
- Prefer borrowing over unnecessary cloning or allocation.
- Use lifetime annotations to express actual relationships rather
  than working around ownership problems.
- Prefer slices and borrowed strings when ownership is unnecessary.
- Use Option and Result rather than sentinel values.
- Prefer exhaustive pattern matching where appropriate.
- Avoid wildcard match arms when explicitly matching variants would
  allow the compiler to detect future changes.
- Implement standard traits where their semantics are appropriate.
- Use #[derive] rather than handwritten implementations when possible.
- Prefer standard library types and facilities over custom equivalents.

Do not use String as a universal representation for structured data.
Use appropriate types such as Path, PathBuf, OsStr, OsString, Duration,
and SocketAddr where applicable.

Use explicit conversions when crossing semantic boundaries.

## Code Style

### Line Width

Prefer a maximum line width of 80 characters throughout the project,
including source code, comments, documentation, and tests.

Exceptions are acceptable when breaking a line would substantially
reduce readability or is impractical, such as URLs and some string
literals.

Configure rustfmt accordingly in rustfmt.toml:

    max_width = 80

Do not manually fight rustfmt. Prefer restructuring expressions when
doing so improves readability.

### Control Flow

- Prefer early returns, guard clauses, and short-circuit evaluation
  over deeply nested conditional logic.
- Use the ? operator for straightforward error propagation.
- Prefer match, if let, and let else where they improve clarity.
- Avoid unnecessarily complicated iterator chains.
- Use iterators when they are clearer than explicit loops.
- Use explicit loops when they are clearer than iterators.
- Keep the normal execution path easy to follow.

### Naming

- Follow standard Rust naming conventions.
- Choose descriptive names that communicate intent.
- Avoid unnecessary abbreviations.
- Short names are acceptable for conventional, narrowly scoped
  variables.
- Avoid redundant names that repeat information already expressed by
  the surrounding type or module.
- Name functions according to what they do, not how they do it.

### Functions and Modules

- Keep functions focused on a single responsibility.
- Extract helpers when they improve readability or eliminate
  meaningful duplication.
- Avoid excessive fragmentation into trivial helper functions.
- Prefer small, cohesive modules with narrow public interfaces.
- Keep implementation details private.
- Use pub(crate) instead of pub when external visibility is
  unnecessary.
- Avoid unnecessary re-exports.
- Do not introduce a library interface solely to make every internal
  function publicly accessible to tests.

### Comments

Comments should explain intent, invariants, tradeoffs, and reasoning.

Do not write comments that merely restate the code.

Document non-obvious behavior, particularly:

- Ownership and lifetime constraints.
- Concurrency invariants.
- Filesystem assumptions.
- Platform-specific behavior.
- Error recovery decisions.
- Security-sensitive operations.
- Performance tradeoffs.

Remove or update comments when the corresponding implementation
changes.

## Formatting and Linting

All Rust code must be formatted with rustfmt.

Enable the following Clippy lint groups at the crate level:

    #![warn(clippy::all, clippy::nursery, clippy::pedantic)]

Apply these attributes to each first-party crate root.

Clippy warnings are treated as errors during validation.

Run the following commands before considering a change complete:

    cargo fmt --all -- --check
    cargo check --workspace --all-targets --all-features
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo test --workspace --all-features

During development, use cargo fmt --all to apply formatting.

If feature combinations are mutually exclusive, validate the supported
feature combinations separately and document the reason.

Do not suppress Clippy warnings merely to make the build pass.

When a lint suppression is genuinely justified:

- Apply it at the narrowest possible scope.
- Suppress only the specific lint involved.
- Include a comment explaining why the suppression is appropriate.
- Prefer #[expect(...)] when the lint is expected to trigger.

Do not globally disable pedantic or nursery lints.

Do not add broad allow attributes without explicit justification.

## Error Handling

Errors are part of the program's interface.

- Use Result for recoverable failures.
- Propagate errors rather than silently discarding them.
- Add meaningful context when crossing subsystem boundaries.
- Include relevant paths, host names, builder names, or operations
  in error messages.
- Preserve underlying error information.
- Distinguish configuration errors from operational failures.
- Use structured error types when callers need to distinguish
  different failure modes.
- Use anyhow for application-level error propagation where appropriate.

Avoid unwrap() and expect() in production code unless an invariant
makes failure impossible. Document that invariant when it is not
obvious.

Panics must not be used for ordinary operational failures.

Using unwrap() and expect() in tests is acceptable when doing so
improves clarity.

Never silently ignore a Result. If an error is intentionally ignored,
make that decision explicit and document it when necessary.

## Performance

Performance matters, but optimization should be grounded in actual
requirements and evidence.

- Avoid unnecessary allocations, copies, and clones.
- Avoid unnecessary filesystem operations and subprocess creation.
- Avoid repeated parsing of the same data.
- Avoid unnecessary synchronization.
- Reuse existing build artifacts and caches.
- Avoid transferring unchanged source files.
- Prefer streaming over buffering entire inputs when appropriate.
- Consider algorithmic complexity before micro-optimizing.
- Keep expensive work off common execution paths when possible.
- Defer work until it is actually needed.

Do not make the common case more expensive merely to simplify a rare
failure or edge case.

Benchmark meaningful performance changes when practical.

Do not sacrifice correctness or substantially increase complexity for
unmeasured performance improvements.

## Concurrency

Prefer straightforward concurrency using standard library threads and
synchronization primitives.

Do not introduce an asynchronous runtime unless the requirements
clearly justify one.

- Execute independent builder jobs concurrently.
- Avoid unnecessary serialization of independent operations.
- Prefer ownership transfer and message passing over shared mutable
  state when practical.
- Keep lock scopes small.
- Do not hold locks while performing blocking I/O or waiting for
  subprocesses unless explicitly required by an invariant.
- Avoid unbounded thread creation.
- Ensure all spawned threads and subprocesses are properly managed.
- Ensure failures in one job do not unnecessarily cancel unrelated
  jobs.
- Avoid busy waiting.
- Document synchronization invariants.

Consider concurrent invocations of cargo-ssh-deploy, not just concurrency
within a single invocation.

Persistent build directories and shared resources must not be
corrupted by overlapping deployments.

## Subprocess Management

Use std::process::Command for invoking external programs.

Prefer existing system utilities such as ssh, scp, rsync, and cargo
over implementing equivalent functionality.

- Pass local command arguments individually.
- Do not invoke a shell when direct execution is sufficient.
- Check subprocess exit statuses.
- Distinguish process creation failures from unsuccessful exits.
- Preserve useful stdout and stderr diagnostics.
- Avoid deadlocks caused by undrained subprocess pipes.
- Ensure subprocesses are reaped.
- Consider interruption and cleanup behavior.
- Do not assume external commands always succeed.

Use the CARGO environment variable for local Cargo invocations when
available.

Do not assume interactive and noninteractive SSH sessions have
identical environments.

## Remote Command Safety

Treat remote shell execution as a distinct security boundary.

Arguments passed to ssh may ultimately be interpreted by a remote
shell even when the local invocation uses std::process::Command.

- Centralize remote shell argument quoting.
- Test quoting thoroughly.
- Never interpolate unescaped values into remote shell commands.
- Handle whitespace, quotes, and shell metacharacters correctly.
- Validate host names and prevent option injection.
- Expand remote home-directory paths on the remote machine.
- Do not accidentally expand remote paths using the local environment.
- Do not expose credentials or secrets in logs.
- Do not disable SSH host-key verification.
- Do not manage SSH passwords or private keys.

Use the user's existing SSH configuration and authentication
infrastructure.

Configuration files are trusted to select deployment commands, but
their values must still be handled correctly as arguments.

## Filesystem Safety

Filesystem operations must be narrowly scoped and predictable.

- Use Path and PathBuf rather than manually concatenating paths.
- Do not assume all filesystem paths are valid UTF-8.
- Handle symbolic links deliberately.
- Validate paths before destructive operations.
- Never recursively delete an unchecked or ambiguous path.
- Keep persistent build caches separate from synchronized source trees.
- Use unique temporary filenames and directories.
- Clean up temporary artifacts when practical.
- Preserve existing installed binaries until replacements are ready.

Binary installation must use atomic replacement.

Transfer the new executable to a temporary file in the destination
directory, set its permissions, and rename it into place.

Do not truncate or overwrite an existing executable in place.

Do not assume a rename is atomic across filesystem boundaries.

## Source Synchronization

Source synchronization must preserve the developer's current working
tree, including uncommitted changes.

- Do not require a Git commit or push before deployment.
- Preserve persistent Cargo build caches.
- Avoid synchronizing unnecessary build artifacts.
- Handle deleted source files correctly.
- Do not blindly transfer secrets or unrelated local files.
- Do not silently omit required build inputs.
- Report unsupported workspace layouts clearly.

Take particular care when using rsync with deletion enabled.

Deletion must be restricted to the intended project-specific source
directory.

Never allow source synchronization to delete the persistent target
directory or unrelated remote files.

## Configuration

Configuration should be explicit, predictable, and easy to understand.

- Deserialize configuration into strongly typed structures.
- Separate raw configuration from validated runtime configuration
  when doing so simplifies the implementation.
- Validate configuration before performing remote operations.
- Reject unknown fields rather than silently accepting typos.
- Provide sensible, documented defaults.
- Do not silently recover from malformed configuration.
- Report configuration errors with sufficient context.
- Keep configuration resolution separate from deployment execution.

Prefer resolving names, references, and defaults once during planning
rather than repeatedly during execution.

Do not infer binary compatibility solely from architecture or target
triple.

## Dependencies

Prefer the standard library when it provides an adequate solution.

Third-party dependencies are appropriate when they provide meaningful
functionality, reliability, or maintainability benefits.

Before adding a dependency, consider:

- Whether it is actually necessary.
- Maintenance status.
- Transitive dependency cost.
- Compile-time impact.
- Runtime overhead.
- Platform compatibility.
- Licensing.
- Security implications.

Avoid adding large frameworks for small problems.

Commit Cargo.lock because cargo-ssh-deploy is an application.

Do not update unrelated dependencies as part of an ordinary change.

## Unsafe Code

Avoid unsafe Rust unless it is necessary and provides a clear benefit.

Prefer safe abstractions.

Any unsafe block must include a SAFETY comment documenting the
invariants that make the operation sound.

Unsafe code must be narrowly scoped and independently reviewable.

Do not use unsafe code to work around ordinary ownership or lifetime
issues.

## Testing

Tests are a required part of implementing functionality.

- Add tests for new behavior.
- Add regression tests for bug fixes.
- Test failure paths as well as successful operations.
- Prefer deterministic tests.
- Avoid arbitrary sleeps and timing-dependent assertions.
- Test observable behavior rather than implementation details.
- Keep tests independent of execution order.
- Use temporary directories for filesystem tests.
- Do not modify the developer's actual configuration or installed
  binaries during testing.

Unit tests should generally live alongside the implementation.

Integration tests should exercise the public command-line interface
and interactions between subsystems.

Use mock executables or controlled subprocesses to test interactions
with ssh, scp, rsync, and cargo.

Automated tests must not require access to real deployment hosts,
SSH credentials, or a particular LAN configuration.

Avoid introducing elaborate mocking abstractions into production code
solely for testing.

## Documentation

### README.md

Maintain an accurate and up-to-date README.md.

The README is the primary user-facing documentation and should include:

- Project overview and motivation.
- Installation instructions.
- System prerequisites.
- Configuration file location and format.
- Complete configuration examples.
- Command-line usage and examples.
- Explanation of builders and deployment destinations.
- Native and cross-compilation workflows.
- Troubleshooting guidance.
- Known limitations.

Update the README whenever a change affects user-visible behavior,
configuration, installation, prerequisites, or supported workflows.

Examples must remain consistent with the actual implementation.

Do not document functionality that has not been implemented.

### Rust Documentation

Use rustdoc comments for public interfaces and important internal
contracts.

Document relevant error conditions, panics, and safety requirements.

Do not add boilerplate documentation that merely repeats function
names or signatures.

Include examples when they meaningfully improve understanding.

### CHANGELOG.md

Maintain an up-to-date CHANGELOG.md following Keep a Changelog:

    https://keepachangelog.com/en/1.1.0/

Use Semantic Versioning:

    https://semver.org/

The changelog must contain an Unreleased section at the top.

Use the following categories where applicable:

- Added
- Changed
- Deprecated
- Removed
- Fixed
- Security

Example:

    # Changelog

    All notable changes to this project will be documented here.

    The format is based on Keep a Changelog, and this project
    adheres to Semantic Versioning.

    ## [Unreleased]

    ### Added

    - Support concurrent builds across configured builders.

    ### Fixed

    - Preserve existing executables when a transfer fails.

    ## [0.1.0] - YYYY-MM-DD

    ### Added

    - Initial release.

Record notable user-facing changes under Unreleased as part of the
same change that implements them.

Write changelog entries for users, not as a dump of Git commit
messages.

Avoid entries for trivial internal refactoring, formatting, or test
changes unless they have a meaningful user-facing impact.

Do not create a new release section, assign a release date, or bump
the package version unless explicitly requested.

Maintain release comparison links when the repository URL and
corresponding release tags are available.

## Compatibility

Preserve documented behavior unless a breaking change is explicitly
intended.

Consider compatibility when modifying:

- Configuration schemas.
- Command-line arguments.
- Exit statuses.
- Installation paths.
- Persistent build directory layouts.
- Documented output formats.

Do not silently reinterpret existing configuration values.

The primary supported platforms are Linux and macOS.

Avoid Linux-specific assumptions in otherwise portable code.

Platform-specific functionality should be isolated behind appropriate
conditional compilation or narrowly scoped abstractions.

## Git and Repository Hygiene

- Keep changes focused on the requested task.
- Preserve unrelated local modifications.
- Do not revert changes made by the user.
- Do not commit generated build artifacts.
- Do not commit credentials or machine-specific configuration.
- Keep .gitignore accurate.
- Commit Cargo.lock.
- Agents may commit changes without a separate request once the entire
  requested feature or change is implemented and meets the Definition
  of Done below, unless the user instructs otherwise.
- Do not commit partial implementations or intermediate steps in a larger
  task, such as the first step of a refactor. Completing an individual
  step does not authorize a commit while requested work remains.
- Include only changes belonging to the completed task in a commit.
- Do not create tags, branches, or releases unless requested.
- Do not push changes unless explicitly requested.
- Never perform destructive Git operations without explicit approval.

## Working Process

Before making changes:

1. Read the relevant existing implementation and tests.
2. Review the project specification and documentation.
3. Identify relevant invariants and failure modes.
4. Determine the smallest coherent change that satisfies the task.

While implementing:

1. Follow the engineering standards in this document.
2. Keep changes focused.
3. Add or update tests.
4. Update README.md when user-facing behavior changes.
5. Update CHANGELOG.md for notable changes.

Before finishing:

1. Run cargo fmt --all.
2. Run the required formatting, checking, linting, and test commands.
3. Review the resulting diff for unintended changes.
4. Verify that documentation matches the implementation.
5. Resolve all introduced warnings and test failures.

Do not claim that validation succeeded unless the corresponding
commands were actually executed successfully.

If validation cannot be completed, explain which checks were not run
and why.

## Definition of Done

A change is complete when:

- The requested functionality is implemented.
- The implementation is clean and idiomatic.
- Relevant invariants and failure modes are handled.
- Formatting checks pass.
- Compilation succeeds.
- Clippy passes with warnings treated as errors.
- Relevant tests pass.
- README.md is accurate and current.
- CHANGELOG.md contains appropriate entries.
- No unrelated changes or unnecessary dependencies were introduced.
- Any remaining limitations are explicitly documented.
