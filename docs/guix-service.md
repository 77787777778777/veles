# Veles gateway as a Guix service

`(veles-agent service)` is the Guix counterpart of `nixosModules.default`.
The Nix module remains available; this module uses Guix Home and Shepherd,
not systemd.  A consumer obtains the package from this flake and passes that
same value to the service.  In a goonix flake, its `outputs` function can
obtain the package from an input named `veles-agent` as follows:

```scheme
(use-modules (guix flakes support))
(define veles-package
  (input-output in 'veles-agent 'packages 'veles-agent))
```

Here `in` is the flake evaluator's input context.  A plain Guix Home/system
configuration can instead bind `package` to a package object constructed by
the consumer, including one wrapping the flake-built store output; the
service's consumer check demonstrates that form.  The important point is
that `package` is a real package value supplied by the consumer;
`veles-agent-package` is not a service-provided global variable.

## Workstation / user scope

```scheme
(use-modules (gnu home)
             (gnu services)
             (gnu home services shepherd)
             (veles-agent service))

(home-environment
 (services
  (list
   (service home-shepherd-service-type)
   (service veles-gateway-home-service-type
            (veles-gateway-configuration
             ;; Bind veles-package to this flake's packages.veles-agent.
             (package veles-package)
             (dev-tree "veles-agent")
             ;; This is the choice laptop-system/home.scm already makes.
             (dev-auto-start? #t)
             ;; The packaged gateway can also start at login, if wanted.
             (auto-start? #f)
             (dev-profile "debug"))))))
```

The service installs `veles-gateway` (the packaged binary) and, when
`dev-tree` is set, `veles-gateway-dev` (the tree's `target/debug/veles` or
`target/release/veles`).  A relative tree is resolved from `$HOME` at
startup; an absolute tree is unchanged.  The development preflight names a
missing executable and says to run `cargo build` in its tree.  The two
services share veles' pid file and ports: run one at a time.

Neither Nix user unit is wanted by default.  `auto-start?`, default `#f`,
controls the packaged home service; `dev-auto-start?`, also default `#f`,
controls development auto-start.  `dev-profile` defaults to `debug`.
`environment` is an alist of extra generated variables, default empty, such
as `'(("VELES_SHELL" . "/run/current-system/profile/bin/bash")
("PATH" . "..."))`.  The laptop's `VELES_SHELL` and composed `PATH` belong in
that field or its existing Home environment, not in this generic service.

Generated `LANG`, `LC_ALL`, desktop/A2A and vault variables come first, then
`environment`, then inherited variables, then the environment file's values.
A name occurs once; a later layer replaces the earlier value.  The
environment file is read at startup from outside the store, so its secrets
are not copied into a world-readable store item.  Its accepted syntax is a
line-oriented subset of systemd's `EnvironmentFile`: blank lines, `#` and
`;` comments, optional `export `, `NAME=value`, surrounding whitespace, and
one pair of matching single or double quotes around a value.  Whitespace
around names and values is trimmed.  A later assignment to the same name
wins.  Escapes, line continuation, variable expansion, and systemd's other
quoting rules are not implemented.

`settings` is a literal TOML string or a file-like object without secrets.
A newline is inserted when needed before the generated `[sandbox]` section.
A settings string or file containing `[sandbox]` together with
`sandbox-backend` is rejected rather than generating two tables.  The user's
own config file remains writable; `install-config?` is system-scope only.
Home scope has no systemd `network-online.target` ordering.  At present the
home service validates sandbox fields but does not install their stable
artifact paths; that wiring is part of step 3(b), not a claim that these
fields already launch a home-scope sandbox.

## System scope

```scheme
(use-modules (gnu)
             (gnu services desktop)
             (veles-agent service))

(operating-system
 ;; host-name, bootloader, file-systems, and the other usual fields ...
 (services
  (cons
   (service veles-gateway-service-type
            (veles-gateway-configuration
             (package veles-package)
             (user "veles")
             ;; Defaults to the value of user, as in the Nix module.
             (group "veles")
             (state-directory "/var/lib/veles")
             ;; At least one of settings or environment-file is required.
             (settings "[model]\ndefault = \"test-model\"\n")
             (install-config? #t)))
   %desktop-services)))
```

The system service creates an unprivileged system account with a nologin
shell and a group, creates and owns the state directory, and runs as that
account.  It sets `VELES_HOME`, `HOME`, `USER`, and `LOGNAME`; Shepherd's
setuid/setgid does not provide the account environment that systemd derives
from `User=`.  A system configuration needs a network service providing
Shepherd's `networking` requirement; `%desktop-services` is one such base,
not a requirement to install a desktop.  `install-config?` installs the
generated TOML as `/etc/veles/config.toml`.

`desktop-api?`, `desktop-host`, `desktop-port`, `a2a?`, `a2a-port`, and
`vault-directory` set the corresponding environment variables.  A moved
vault directory is created mode 0700.  The package and the `age` CLI are in
the profile by default; `age-cli?` can disable the latter.  Disabling the
configuration skips validation and removes its Shepherd services, profile
packages, and account contributions.  `veles-gateway-firewall-rules`
returns an nftables snippet for A2A only when `open-firewall?` and `a2a?`
are both true; it never opens the desktop API.  Compose that snippet into
the system's firewall rather than treating it as a complete ruleset.

## Deliberate differences and remaining work

- Systemd `wantedBy` maps to Shepherd `auto-start?`, not to a root-owned
  user symlink.  The Nix defaults are preserved; both home services have
  explicit opt-in fields.
- Shepherd `respawn? #t` respawns after any exit, including status 0.
  Systemd's `Restart=on-failure` leaves a clean exit alone.  The gateway's
  SIGTERM/SIGINT shutdown is a clean exit; its command-center restart uses
  status 76.  The crash-loop guard records abnormal exits and explains them
  on the next boot, while the service manager supplies the actual restart
  brake.  For a final stop under Shepherd, use `herd stop veles-gateway`
  (or `veles-gateway-dev`).  Without a systemd unit, `veles gateway stop`
  requests shutdown through the gateway's local socket and signals the
  pid-file process; its clean exit is eligible for Shepherd respawn.
  `veles gateway restart` also spawns an unsupervised foreground gateway
  when no systemd unit is installed, so use `herd restart` for the managed
  service instead.  This is not presented as equivalent restart policy.  A
  preflight or
  environment-file start failure is final under this Shepherd service,
  whereas systemd can retry a failed start after its five-second delay.
- Systemd `ProtectHome`, `ProtectSystem`, `PrivateTmp`, `BindPaths`, and the
  other systemd hardening switches are not claimed as Shepherd features.
  The system account and state directory are provided; those isolation
  directives are not silently emulated.
- The guest kernel/rootfs packages and their stable user paths are step
  3(b).  Until then, `nspawn` and `firecracker` require an explicit
  `sandbox-image`, and Firecracker also requires `sandbox-kernel`; no
  guessed artifact path is written.  Goonix has no Firecracker or
  systemd-nspawn package here; `e2fsprogs` is supplied for Firecracker.
  The Nix `kernelBase` override is not copied.
- The generated sandbox TOML follows the Nix fields: the default
  `veles-sandbox:latest` image applies outside nspawn/Firecracker,
  `kernel_path` is Firecracker-only, empty mounts are written as
  `mounts = []`, and nonempty mounts use `[[sandbox.mounts]]` tables.
- The three Nix assertions are configuration errors: Firecracker networking
  must be false, Firecracker mounts empty, and system scope needs settings
  or an environment file.  Dev trees in system scope, `install-config?` in
  enabled home scope, inert desktop/A2A settings with the gateway disabled,
  and a settings/sandbox table conflict are errors as well.

## What the check costs and proves

`checks.module-units` evaluates both service scopes, builds the supplied
veles package and generated files, compares whole TOML for each backend,
executes the environment parser, and runs a real user Shepherd 1.0 in a
private scratch HOME/socket with a recording stand-in.  It observes start,
arguments, environment, working directory, running/stopped state, process
termination, exact relative and absolute dev executable paths, and failed
starts with diagnostics while Shepherd remains responsive.  It also checks
vault activation mode 0700 without touching a live vault.  This is more
than Nix's build-nothing text check: it needs the package, Guile and
Shepherd builds.  It is still not a booted VM, real gateway/provider,
root-nspawn, or Firecracker/KVM test.
