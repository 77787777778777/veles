;; The goonix flake of veles-agent, beside the Nix flake (flake.nix, nix/).
;; The definitions are in guix/veles-agent: workspace.scm builds the
;; workspace (the gateway package, the desktop, the process plugins, the
;; overlay modules) and its checks; packages.scm has what goonix lacks
;; (Tcl/Tk 8.6.16, the desktop's Tk, TclCurl, tkimg, ECL 26.5.5, the Racket
;; runtime, typescript-language-server).
;;
;;   guix shell                      the development shell
;;   guix shell -- scripts/check.sh  one command in it
;;   guix build .#veles-agent        the gateway package (bin/veles)
;;   guix build .#veles-desktop      the desktop launcher
;;   guix flake check                the checks
;;
;; The shell is the Nix flake's devShells.default.  Its variables are search
;; paths of the package veles-shell-variables, so that `guix shell
;; --search-paths' (direnv) sets them too.  The Rust compiler is stable;
;; rust-analyzer comes from nightly.  The default shell does not override
;; desktop fonts; `guix shell .#test' supplies the fixed fonts for tests.
(flake
 (format 1)
 (description "Veles Agent, a Rust core and Tcl scripting AI agent framework")
 (modules "guix")
 (inputs
  ;; The Tcl language server the gateway runs (VELES_TCL_LSP), from the
  ;; goonix flake of tcl-lsp, the repository the Nix flake takes it from.
  (tcl-lsp (local "../tcl-lsp-flake")
           (commit "0577141270b3cb6ad77bfa1085dca8b32e904119")
           (as flake))
  ;; Rust toolchains and tools, and the builder that vendors Cargo.lock.
  (toolchains (local "../goonix-toolchains")
              (commit "73a5b2755ce6ecb869d4b77baf79503042fc7ef6")
              (as library)))
 (outputs
  (lambda (in)
    (use-modules (guix packages)
                 (guix gexp)
                 (guix store)
                 (gnu packages base)
                 (gnu packages commencement)
                 (gnu packages compression)
                 (gnu packages graphics)
                 (gnu packages image)
                 (gnu packages linux)
                 (gnu packages llvm)
                 (gnu packages ncurses)
                 (gnu packages nss)
                 (gnu packages pkg-config)
                 (gnu packages rust)
                 (gnu packages rust-apps)
                 (gnu packages sqlite)
                 (gnu packages tcl)
                 (gnu packages tls)
                 (gnu packages version-control)
                 (gnu packages xorg)
                 (toolchains rust tools)
                 (veles-agent packages)
                 (veles-agent workspace)
                 (veles-agent service)
                 (veles-agent service-check)
                 (veles-agent sandbox)
                 (veles-agent kernel)
                 (veles-agent bundles)
                 (veles-agent oci)
                 (ice-9 ftw)
                 (ice-9 textual-ports)
                 (srfi srfi-1))

    (define tcl-lsp (input-output in 'tcl-lsp 'packages 'tcl-lsp))
    (define nspawn-artifact (nspawn-rootfs))
    (define firecracker-init
      (local-file (self-file in "sandbox/firecracker/init.sh")))
    (define firecracker-rootfs-artifact
      (firecracker-rootfs firecracker-init))
    (define firecracker-kernel-artifact (firecracker-kernel))

    (define shell-variables (veles-shell-variables #:tcl-lsp tcl-lsp))
    (define test-shell-variables
      (veles-shell-variables #:tcl-lsp tcl-lsp #:fonts? #t))

    (define version (workspace-version (self-file in "Cargo.toml")))

    (define cargo-lock (self-file in "Cargo.lock"))

    ;; A store item with FILES (files and directories) of the tree, at their
    ;; places, the directories that lead to them, and nothing else: the Nix
    ;; flake's lib.fileset.unions.  (source-set would take each directory
    ;; that leads to a named file whole.)
    (define root (dirname (self-file in "flake.scm")))

    (define (tree name . files)
      (let ((named (map (lambda (file) (string-append root "/" file))
                        (delete-duplicates files))))
        (for-each (lambda (file)
                    (unless (false-if-exception (lstat file))
                      (error "no such file in the tree" file)))
                  named)
        (local-file root name
                    #:recursive? #t
                    #:select?
                    (lambda (file stat)
                      (any (lambda (selected)
                             (or (string=? file selected)
                                 (string-prefix? (string-append selected "/")
                                                 file)
                                 (and (eq? 'directory (stat:type stat))
                                      (string-prefix? (string-append file "/")
                                                      selected))))
                           named)))))

    (define (entries directory)
      (scandir (self-file in directory)
               (lambda (name) (not (member name '("." ".."))))))

    ;; The pages the `veles_docs' tool carries: the README, and every page
    ;; of docs/ but the owner's notes in docs/issues (the Nix flake's
    ;; selfDocs).
    (define self-docs
      (cons "README.md"
            (let loop ((directory "docs"))
              (append-map
               (lambda (name)
                 (let ((file (string-append directory "/" name)))
                   (cond ((string=? file "docs/issues") '())
                         ((eq? 'directory
                               (stat:type (stat (self-file in file))))
                          (loop file))
                         ((string-suffix? ".md" name) (list file))
                         (else '()))))
               (entries directory)))))

    ;; What anything that compiles the workspace reads (the Nix flake's
    ;; rustSrc): the build, the tests and clippy.
    (define rust-source
      (apply tree "veles-agent-source"
             "Cargo.toml" "Cargo.lock" "clippy.toml" "crates" "plugins"
             "veles-desktop" "sandbox" "vendor" "deploy" "examples"
             "docs/extension-api.json" "docs/extension-api-changes.md"
             "docs/extending.md" "docs/plugins.md" "docs/install.md"
             "browser-extension/manifest.json"
             ;; veles-install's release_sig tests read these (PLAN-pq.md D8).
             "scripts/release/release-key-rsa4096.pub.pem"
             "scripts/install/install.sh" "scripts/install/install.ps1"
             ".github/workflows/release.yml"
             self-docs))

    ;; What compiling the engine reads, and nothing the tests read (the Nix
    ;; flake's engineSrc): the process plugins.  Of the engine's catalogs
    ;; only en.yml is compiled in.
    (define engine-source
      (let ((core "crates/veles-core"))
        (apply tree "veles-agent-engine-source"
               "Cargo.toml" "Cargo.lock"
               (string-append core "/locales/en.yml")
               "docs/extending.md" "docs/plugins.md"
               "plugins/veles_api.tcl" "plugins/veles.d.ts"
               "deploy/vps/wg/veles-wg-peers.sh"
               "browser-extension/manifest.json" "vendor"
               (append
                (filter-map (lambda (name)
                              (and (not (string=? name "veles-core"))
                                   (string-append "crates/" name)))
                            (entries "crates"))
                (filter-map (lambda (name)
                              (and (not (string=? name "locales"))
                                   (string-append core "/" name)))
                            (entries core))
                self-docs))))

    (define desktop
      (file-append (tree "veles-desktop" "veles-desktop") "/veles-desktop"))

    ;; What the binary reports about its source: the commit of a clean
    ;; tree, and in a public export the development commit it came from.
    (define revision
      (or (self-revision in) "unreported-dirty-build"))

    (define snapshot-of
      (let ((file (self-file in "SNAPSHOT_OF")))
        (if (file-exists? file)
            (string-trim-right (call-with-input-file file get-string-all)
                               #\newline)
            "")))

    (define veles-agent
      (make-veles-agent
       #:source rust-source
       #:cargo-lock cargo-lock
       #:version version
       #:revision revision
       #:snapshot-of snapshot-of
       #:desktop desktop
       #:ecl veles-ecl-runtime
       #:browser-extension
       (file-append (tree "veles-browser-extension" "browser-extension")
                    "/browser-extension")
       #:skills (file-append (tree "veles-skills" "skills") "/skills")
       #:tcl-lsp tcl-lsp))

    (define (process-plugin crate name binary)
      (make-veles-process-plugin #:crate crate #:name name #:binary binary
                                 #:source engine-source
                                 #:cargo-lock cargo-lock
                                 #:version version))

    (define plugin-echo
      (process-plugin "veles-plugin-echo" "echo" "veles-plugin-echo"))

    (define plugin-atproto
      (process-plugin "veles-atproto" "atproto" "veles-plugin-atproto"))

    ;; The remote-only Podman client is part of the portable payload.
    (define bundle-revision
      (if (string=? revision "unreported-dirty-build")
          "dirty"
          (if (> (string-length revision) 7)
              (string-take revision 7)
              revision)))
    (define portable-bundles
      (make-veles-bundles
       #:veles veles-agent
       #:racket-runtime veles-racket-runtime
       #:ecl-runtime veles-ecl-runtime
       #:echo-plugin plugin-echo
       #:atproto-plugin plugin-atproto
       #:tcl-lsp tcl-lsp
       #:podman-remote podman-remote
       #:revision bundle-revision
       #:license (local-file (self-file in "LICENSE"))
       #:third-party-licenses
       (local-file (self-file in "THIRD_PARTY_LICENSES.md"))
       #:icon (local-file (self-file in "packaging/veles.svg"))))

    (define oci-images
      (make-veles-oci-images #:veles veles-agent #:version version
                             #:revision revision))

    (define clippy (veles-clippy-check veles-agent))

    ;; The pitfall records are not in a public export.
    (define pitfall-records
      (and (file-exists? (self-file in "HANDOFF.md"))
           (file-exists? (self-file in "docs/issues/pitfalls"))
           (tree "veles-pitfall-records" "HANDOFF.md" "docs/issues/pitfalls")))

    ;; The test shell is the default development environment plus its fixed
    ;; font variables, not a second, tool-less profile.  Keep these lists
    ;; shared so the two shells cannot silently drift apart.
    (define development-packages
      (list ;; The Nix shell puts the nightly analyzer ahead of the stable
            ;; toolchain's analyzer; this is a direct link, not a compiler.
            rust-analyzer-nightly
            rust
            (list rust "cargo")
            (list rust "tools")  ;rustfmt and clippy; analyzer above is nightly
            (list rust "rust-src")
            (cargo-watch)
            (cargo-about)
            ;; rustc links through cc, and the C parts of the crates
            ;; (aws-lc-sys, rquickjs-sys, zstd-sys) build with it.
            ;; The Nix shell's cc is clang; clang is here for libclang
            ;; (bindgen) and clangd.
            gcc-toolchain
            clang
            pkg-config
            ;; The memory store, search_files and the podman runner's
            ;; setsid, as in the Nix shell.
            git
            ripgrep
            util-linux
            ;; CARGO_HTTP_CAINFO, so that cargo can fetch crates.
            nss-certs
            openssl
            zlib
            ;; Beneath Racket's libracketcs.a.
            lz4
            libiconv
            ncurses
            sqlite
            ;; The scripting core and the desktop: its Tk is the one
            ;; with the line-break patch, which the Tcl suites run.
            tcl-8.6.16
            tk-desktop
            tcllib
            tclx
            tclcurl
            tkimg
            ;; An offscreen X server for scripts/tcl_tests.sh; the test
            ;; shell's variables supply the fixed fonts, while the default
            ;; shell leaves the user's font configuration alone.
            xorg-server
            xvfb-run
            ;; The decoders lib/media.tcl shells out to.
            libwebp-sans-gl
            resvg
            libheif-sans-pixbuf
            ;; UTF-8 locales, for Tcl's system encoding.
            (libc-utf8-locales-for-target)))

    (define development-environment
      `(;; goonix's ld-wrapper takes the store from NIX_STORE, which
        ;; a Nix shell around `guix shell' sets to /nix/store: it
        ;; would add no RUNPATH for the profile's libraries.  (A
        ;; goonix that sets it for every flake shell makes this
        ;; redundant; older ones need it.)
        ("NIX_STORE" . ,(%store-prefix))
        ;; The gateway and the modules link libveles_runtime.so,
        ;; which cargo puts beside target/debug/veles and the test
        ;; binaries: so that they start outside cargo.  The
        ;; libraries of the store are in RUNPATH through the
        ;; ld-wrapper.
        ("RUSTFLAGS" . "-C link-arg=-Wl,-rpath,$ORIGIN")
        ;; The real-server tests fail instead of skipping when one
        ;; of these is missing.
        ("VELES_TEST_LSP_REQUIRE"
         . "clangd,rust-analyzer,typescript-language-server,tsc,racket,ecl,cargo,clang,tcl-lsp")))

    `((services
       ;; These are Guix service types, not packages or a renamed NixOS
       ;; module.  They are listed without lowering; consumers import
       ;; (veles-agent service) and choose the scope explicitly.
       (default . ,veles-gateway-home-service-type)
       (home . ,veles-gateway-home-service-type)
       (system . ,veles-gateway-service-type))
      (packages
       (default . ,veles-agent)
       (veles-agent . ,veles-agent)
       (veles-desktop . ,(make-veles-desktop desktop #:version version))
       ;; Process plugins, one static executable each; `echo' is the
       ;; example the host's tests run.
       (veles-plugin-echo . ,plugin-echo)
       (veles-plugin-atproto . ,plugin-atproto)
       ;; A whole package with the example overlay module in it
       ;; (veles-with-modules; examples/overlay-module).
       (veles-overlay-example
        . ,(veles-with-modules
            veles-agent
            `(("greeter"
               . ,(file-append (tree "veles-overlay-greeter"
                                     "examples/overlay-module")
                               "/examples/overlay-module")))))
       ;; The development shell's parts.
       (tcl . ,tcl-8.6.16)
       (tk . ,tk-8.6.16)
       (tk-desktop . ,tk-desktop)
       (tclcurl . ,tclcurl)
       (tkimg . ,tkimg)
       (ecl . ,veles-ecl-runtime)
       (racket-runtime . ,veles-racket-runtime)
       (rust-analyzer-nightly . ,rust-analyzer-nightly)
       (typescript-language-server . ,typescript-language-server)
       (shell-variables . ,shell-variables)
       (unifont-source . ,unifont-source)
       (test-shell-variables . ,test-shell-variables)
       (podmanRemote . ,podman-remote)
       (ociImage . ,(assoc-ref oci-images 'ociImage))
       (ociSignerImage . ,(assoc-ref oci-images 'ociSignerImage))
       ;; Keep the Nix attributes' names for consumers of these packages.
       (nspawnRootfs . ,nspawn-artifact)
       (firecrackerRootfs . ,firecracker-rootfs-artifact)
       (firecrackerKernel . ,firecracker-kernel-artifact)
       (bundleTree . ,(bundle-tree portable-bundles))
       (bundleArchive . ,(bundle-archive portable-bundles))
       (bundleAppImage . ,(bundle-appimage portable-bundles)))
      (checks
       (nspawn-rootfs . ,(nspawn-rootfs-check nspawn-artifact))
       (firecracker-rootfs
        . ,(firecracker-rootfs-check firecracker-rootfs-artifact
                                     firecracker-init))
       (firecracker-kernel
        . ,(firecracker-kernel-check firecracker-kernel-artifact))
       (bundle-tree . ,(bundle-check portable-bundles 'tree))
       (bundle-archive . ,(bundle-check portable-bundles 'archive))
       (bundle-appimage . ,(bundle-check portable-bundles 'appimage))
       (podman-remote . ,(podman-remote-check))
       ;; The release package builds and installs; the suite is `tests'.
       (veles-agent . ,veles-agent)
       (module-units . ,(veles-module-units-check veles-agent))
       (tests . ,(veles-tests-check veles-agent #:after clippy
                                    #:tcl-lsp tcl-lsp
                                    #:shell-root
                                    (car ((@@ (veles-agent workspace)
                                              shell-test-root)))))
       (clippy . ,clippy)
       (rustfmt . ,(veles-rustfmt-check rust-source))
       (tcl-desktop
        . ,(veles-tcl-desktop-check
            (tree "veles-tcl-desktop-tree"
                  "veles-desktop" "scripts" "browser-extension"
                  "crates/veles-core/src" "crates/veles-frontends/src"
                  "crates/veles-core/locales"
                  "android/androwish/gnss-status.patch" "flake.nix")
            #:shell-root (car ((@@ (veles-agent workspace) shell-test-root)))))
       (pitfall-numbers
        . ,(veles-pitfall-check
            pitfall-records
            (local-file (self-file in "scripts/check-pitfall-numbers.tcl")
                        "check-pitfall-numbers.tcl")))
       (plugin-echo-static . ,plugin-echo)
       (plugin-atproto-static . ,plugin-atproto)
       ;; AndroWish's SDL text input, on the host: no Android SDK.
       (androwish-sdl-textinput
        . ,(veles-androwish-sdl-textinput-check
            (veles-androwish-source
             (map (lambda (name)
                    (local-file (self-file in (string-append
                                               "android/androwish/" name
                                               ".patch"))
                                (string-append name ".patch")))
                  '("platform-apis" "gnss-status" "font-fallback" "clipboard"
                    "touch" "title-font" "sdl-background-poll"
                    "notification-channel" "pendingintent-flags"
                    "sdl-textinput-split"))
             (local-file (self-file in "nix/tk-kinsoku.patch")
                         "tk-kinsoku.patch"))
            (local-file (self-file in
                                   "android/androwish/sdl-textinput-harness.c")
                        "sdl-textinput-harness.c"))))
      (shells
       (default
        . ,(shell
            (packages (append development-packages (list shell-variables)))
            (environment development-environment)))
       (test
        . ,(shell
            (packages (append development-packages
                              (list test-shell-variables)))
            (environment development-environment)))
       ;; The Nix app `pool-three-rehearsal`'s environment, as a goonix
       ;; entry: run scripts/g-three-nodes.sh inside it.
       (pool-three-rehearsal
        . ,(shell
            (packages (append development-packages (list shell-variables)
                              (list veles-agent veles-pool-env)))
            (environment development-environment))))))))
