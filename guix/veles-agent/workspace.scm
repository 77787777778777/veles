;;; The veles-agent workspace as goonix packages, used by ../../flake.scm: the
;;; gateway package (the Nix flake's packages.default), the desktop launcher,
;;; the static process plugins, the overlay-module builder, and the checks.
;;; flake.scm gives each procedure the parts of the tree it reads, so that a
;;; change elsewhere in the tree rebuilds nothing.

(define-module (veles-agent workspace)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module (guix utils)
  #:use-module (guix download)
  #:use-module (guix build-system gnu)
  #:use-module (guix build-system trivial)
  #:use-module ((guix licenses) #:prefix license:)
  #:use-module (gnu packages base)
  #:use-module (gnu packages bash)
  #:use-module (gnu packages compression)
  #:use-module (gnu packages fonts)
  #:use-module (gnu packages graphics)
  #:use-module (gnu packages image)
  #:use-module (gnu packages linux)
  #:use-module (gnu packages llvm)
  ;; Prefixed: make-veles-process-plugin calls its target triple musl.
  #:use-module ((gnu packages musl) #:prefix libc:)
  #:use-module (gnu packages ncurses)
  #:use-module (gnu packages node)
  #:use-module (gnu packages nss)
  #:use-module (gnu packages pkg-config)
  #:use-module (gnu packages rust)
  #:use-module (gnu packages rust-apps)
  #:use-module (gnu packages sqlite)
  #:use-module (gnu packages ssh)
  #:use-module (gnu packages tcl)
  #:use-module (gnu packages tls)
  #:use-module (gnu packages version-control)
  #:use-module (gnu packages virtualization)
  #:use-module (gnu packages web)
  #:use-module (gnu packages xorg)
  #:use-module (toolchains rust)
  #:use-module (toolchains rust build)
  #:use-module (veles-agent packages)
  #:use-module (ice-9 match)
  #:use-module (ice-9 regex)
  #:use-module (ice-9 textual-ports)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-26)
  #:export (workspace-version
            veles-cargo-vendor
            make-veles-agent
            veles-with-modules
            make-veles-desktop
            make-veles-process-plugin
            veles-clippy-check
            veles-tests-check
            veles-rustfmt-check
            veles-tcl-desktop-check
            veles-pitfall-check
            veles-androwish-source
            veles-androwish-sdl-textinput-check))

(define (workspace-version cargo-toml)
  "Return the version of [workspace.package] in CARGO-TOML, a file name."
  (let loop ((lines (string-split (call-with-input-file cargo-toml
                                    get-string-all)
                                  #\newline))
             (in-table? #f))
    (match lines
      (() (error "no version in [workspace.package] of" cargo-toml))
      ((line . rest)
       (let ((line (string-trim-both line)))
         (cond ((string-prefix? "[" line)
                (loop rest (string=? line "[workspace.package]")))
               ((and in-table?
                     (regexp-exec (make-regexp "^version = \"([^\"]+)\"$")
                                  line))
                => (lambda (m) (match:substring m 1)))
               (else (loop rest in-table?))))))))

;;;
;;; The crates.
;;;

(define (veles-cargo-vendor cargo-lock)
  "Return every crate that CARGO-LOCK names, vendored by goonix-toolchains.
The git checkout hashes are the Nix flake's cargoLock.outputHashes: one,
the tcltk workspace whose tcl and tcl_derive crates this workspace uses."
  (cargo-vendor-directory
   cargo-lock #:name "veles-agent"
   #:git-hashes
   `(("6a47ce0e120091f4dd72b89d38fd72808cdc81b3"
      . "1315dvw1w8f2n4r5ynlplmbvfag2jci2gyqa7nc26hsy1wf1yfbq"))))

(define (cargo-configure vendor configuration)
  "A phase that gives cargo a home whose configuration, CONFIGURATION, takes
every crate from VENDOR, and nothing from the network.  The crates are a
copy in the build directory, as the Nix flake's cargoSetupHook makes:
panic locations name the files rustc compiled, which would otherwise make
the vendor directory of the store a reference."
  #~(lambda _
      (let ((vendor (string-append (dirname (getcwd)) "/cargo-vendor"))
            (home (string-append (dirname (getcwd)) "/cargo-home")))
        (copy-recursively #$vendor vendor #:log (%make-void-port "w"))
        (mkdir-p home)
        (call-with-output-file (string-append home "/config.toml")
          (lambda (port) (display #$configuration port)))
        (substitute* (string-append home "/config.toml")
          (((regexp-quote #$vendor)) vendor))
        (setenv "CARGO_HOME" home))
      (setenv "CC" "gcc")
      (setenv "CXX" "g++")))

;;;
;;; The gateway package.
;;;

(define (rust-triple)
  ;; The Rust triple of the build machine, on the build side.
  #~(match (string-split %host-type #\-)
      ((cpu . _) (string-append cpu "-unknown-linux-gnu"))))

(define* (workspace-environment #:key revision snapshot-of
                               (ecl veles-ecl-runtime))
  "The variables the Nix flake's buildEnv and velesPkg give every build of
the workspace, as a G-expression for an alist."
  #~(list (cons "TCL_LIBRARY" #$(file-append tcl-8.6.16 "/lib/tcl8.6"))
          (cons "TK_LIBRARY" #$(file-append tk-8.6.16 "/lib/tk8.6"))
          ;; bindgen, for the tcl crate's clib.
          (cons "LIBCLANG_PATH" #$(file-append clang "/lib"))
          ;; crates/veles-lang-racket and crates/veles-lang-lisp link these
          ;; and boot from them; the homes are baked into the binaries.
          (cons "VELES_RACKET_HOME" #$veles-racket-runtime)
          (cons "VELES_RACKET_LIBS"
                (string-join (list #$(file-append lz4 "/lib")
                                   #$(file-append libiconv "/lib")
                                   #$(file-append zlib "/lib")
                                   #$(file-append ncurses "/lib"))
                             ":"))
          (cons "VELES_ECL_HOME" #$ecl)
          ;; The gateway and the modules need libveles_runtime.so and
          ;; libstd-*.so, which go to lib/.  The store's libraries get their
          ;; RUNPATH entries from goonix's ld-wrapper (Nix lists them here).
          (cons "RUSTFLAGS" "-C link-arg=-Wl,-rpath,$ORIGIN/../lib")
          ;; crates/veles-frontends/build.rs stamps both into the binary.
          (cons "VELES_SOURCE_REVISION" #$revision)
          (cons "VELES_SNAPSHOT_OF" #$snapshot-of)
          ;; For the tests: the plugin .so tests fail instead of skipping.
          (cons "VELES_REQUIRE_PLUGIN_SO" "1")))

(define (tcllibpath)
  ;; TCLLIBPATH of the Nix flake's wrappers: TclCurl, Img and tcllib.
  #~(string-join
     (list #$(file-append tclcurl "/lib")
           #$(file-append tkimg "/lib")
           (match (scandir #$(file-append tcllib "/lib")
                           (cut string-prefix? "tcllib" <>))
             ((directory)
              (string-append #$(file-append tcllib "/lib/") directory))))
     " "))

(define %installation-check
  ;; The Nix flake's installCheckPhase of velesPkg, for bash: the installed
  ;; program renders its translations, lists its bundled Tcl plugins from a
  ;; home that has none, names the shipped Tcl language server, and that
  ;; server answers an LSP handshake with no environment of its own.
  "set -eu -o pipefail
out=$VELES_OUT
test -f $out/share/veles/locales/de.yml
out_de=$(HOME=$TMPDIR/ic VELES_LOCALE=de $out/bin/veles memory doctor)
echo \"$out_de\" | grep -q 'Speicher-Diagnose' \\
  || { echo \"installed veles rendered no German: $out_de\" >&2; exit 1; }
listed=$(HOME=$TMPDIR/ic-plugins $out/bin/veles plugins list)
echo \"$listed\" | grep -q 'tcl-anthropic-driver .*src=bundled' \\
  || { echo \"installed veles does not list bundled tcl-anthropic-driver: $listed\" >&2; exit 1; }
grep -q \"VELES_TCL_LSP.*$VELES_TCL_LSP\" $out/bin/veles \\
  || { echo 'installed veles does not name the shipped tcl-lsp' >&2; exit 1; }
lsp_msg() { printf 'Content-Length: %d\\r\\n\\r\\n%s' \"${#1}\" \"$1\"; }
{
  lsp_msg '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"processId\":null,\"rootUri\":null,\"capabilities\":{}}}'
  lsp_msg '{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}'
  lsp_msg '{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"shutdown\",\"params\":null}'
  lsp_msg '{\"jsonrpc\":\"2.0\",\"method\":\"exit\",\"params\":null}'
} | env -i HOME=$TMPDIR TMPDIR=$TMPDIR $VELES_TCL_LSP > $TMPDIR/tcl-lsp.out
grep -q '\"hoverProvider\"' $TMPDIR/tcl-lsp.out \\
  || { echo 'the shipped tcl-lsp did not answer initialize:' >&2; cat $TMPDIR/tcl-lsp.out >&2; exit 1; }
")

(define* (make-veles-agent #:key source cargo-lock version
                           (revision "unreported-dirty-build")
                           (snapshot-of "")
                           (ecl ecl-26.5.5)
                           desktop browser-extension skills tcl-lsp)
  "Return the gateway package: the workspace in SOURCE built as the Nix
flake's velesPkg builds it, from the crates of CARGO-LOCK (a file name, read
now).  DESKTOP, BROWSER-EXTENSION and SKILLS are directories that are
installed or named by the wrapper; TCL-LSP is the package or flake output
whose bin/tcl-lsp the gateway runs.  REVISION and SNAPSHOT-OF are what the
binary reports about its source."
  (define vendor (veles-cargo-vendor cargo-lock))
  (define configuration (cargo-vendor-configuration vendor cargo-lock))

  (package
    (name "veles-agent")
    (version version)
    (source source)
    (build-system gnu-build-system)
    (arguments
     (list
      #:tests? #f                       ;the suite is the tests check
      #:modules '((guix build gnu-build-system)
                  (guix build utils)
                  (ice-9 ftw)
                  (ice-9 match)
                  (ice-9 regex)
                  (srfi srfi-26))
      ;; The toolchain stays out, as in the Nix flake: its libstd is
      ;; copied, and the RUNPATH entry the ld-wrapper gives it is removed.
      #:disallowed-references (list rust vendor ecl-26.5.5)
      #:phases
      #~(modify-phases %standard-phases
          (delete 'bootstrap)
          (replace 'configure
            (lambda args
              (apply #$(cargo-configure vendor configuration) args)
              (for-each (match-lambda ((name . value) (setenv name value)))
                        #$(workspace-environment #:revision revision
                                                 #:snapshot-of snapshot-of
                                                 #:ecl ecl))))
          (replace 'build
            (lambda* (#:key parallel-build? #:allow-other-keys)
              ;; buildRustPackage's command: everything but veles-runtime,
              ;; which must build as a dependency (scripts/precommit.sh says
              ;; why), for the explicit host target, in the release profile.
              (invoke "cargo" "build" "--offline" "--locked"
                      "-j" (number->string
                            (if parallel-build? (parallel-job-count) 1))
                      "--target" #$(rust-triple) "--release"
                      "--workspace" "--exclude" "veles-runtime")))
          (delete 'check)
          (replace 'install
            (lambda _
              (let* ((built (string-append "target/" #$(rust-triple)
                                           "/release"))
                     (bin (string-append #$output "/bin"))
                     (lib (string-append #$output "/lib"))
                     (share (string-append #$output "/share/veles"))
                     (library? (cute string-match
                                     "\\.(so(\\.[0-9.]+)?|a|dylib)$" <>))
                     (files (map (cut string-append built "/" <>)
                                 (scandir built
                                          (lambda (name)
                                            (not (member name
                                                         '("." "..")))))))
                     (regular? (lambda (file)
                                 (eq? 'regular (stat:type (stat file))))))
                ;; As cargoInstallHook: the executables at the top of the
                ;; release directory to bin/, the shared libraries and
                ;; archives there to lib/.
                (for-each (cut install-file <> bin)
                          (filter (lambda (file)
                                    (and (regular? file)
                                         (not (library? file))
                                         (not (zero? (logand
                                                      #o111
                                                      (stat:perms
                                                       (stat file)))))))
                                  files))
                (for-each (cut install-file <> lib)
                          (filter (lambda (file)
                                    (and (regular? file) (library? file)))
                                  files))
                ;; The standard library the gateway and the modules link.
                (for-each (cut install-file <> lib)
                          (find-files (string-append #$rust "/lib/rustlib/"
                                                     #$(rust-triple) "/lib")
                                      "^libstd-.*\\.so$"))
                (for-each (lambda (name)
                            (unless (file-exists? (string-append lib "/" name))
                              (error "the build lost" name)))
                          '("libveles_runtime.so"
                            "libveles_module_irc.so"
                            "libveles_module_slopdrop.so"
                            "libveles_module_atproto_cmd.so"
                            "libveles_module_telegram.so"
                            "libveles_module_lang_js.so"
                            "libveles_module_lang_racket.so"
                            "libveles_module_lang_lisp.so"))
                ;; The translations, the browser extension, the bundled
                ;; skills (one up from bin/, where config::beside_binary
                ;; looks) and the bundled Tcl plugins.
                (copy-recursively "crates/veles-core/locales"
                                  (string-append share "/locales"))
                (copy-recursively #$browser-extension
                                  (string-append share "/browser-extension"))
                (copy-recursively #$skills (string-append #$output "/skills"))
                (copy-recursively "plugins/examples/tcl-anthropic-driver"
                                  (string-append
                                   share "/plugins/tcl-anthropic-driver"))
                (unless (file-exists?
                         (string-append
                          share "/plugins/tcl-anthropic-driver/plugin.toml"))
                  (error "the bundled Tcl plugin has no plugin.toml")))))
          (add-after 'install 'remove-toolchain-references
            (lambda _
              ;; Binaries name the toolchain's libstd directory in their
              ;; RUNPATH; libstd is in lib/ now.
              (let ((hash (string-take (basename #$rust) 32)))
                (for-each
                 (lambda (file)
                   (invoke "sed" "-i" "-e"
                           (string-append "s|/" hash "-|/"
                                          (make-string 32 #\e) "-|g")
                           file))
                 (filter (lambda (file)
                           (eq? 'regular (stat:type (lstat file))))
                         (append (find-files (string-append #$output "/bin"))
                                 (find-files (string-append #$output
                                                            "/lib"))))))))
          (add-after 'remove-toolchain-references 'check-gateway-links
            (lambda _
              ;; The gateway links no Rust dylib but the runtime: a module
              ;; it mapped at startup would be the copy every later load of
              ;; that module binds to.
              (invoke "bash" "-c" "
if readelf -d \"$0\" | grep NEEDED | grep -v 'libveles_runtime\\.so' | grep -q 'libveles_'; then
  echo 'the gateway links a module:' >&2
  readelf -d \"$0\" | grep NEEDED >&2
  exit 1
fi" (string-append #$output "/bin/veles"))))
          (add-after 'check-gateway-links 'wrap
            (lambda* (#:key inputs #:allow-other-keys)
              (wrap-program (string-append #$output "/bin/veles")
                #:sh (search-input-file inputs "bin/bash")
                `("TCL_LIBRARY" = (,#$(file-append tcl-8.6.16 "/lib/tcl8.6")))
                `("TK_LIBRARY" = (,#$(file-append tk-desktop "/lib/tk8.6")))
                `("TCLLIBPATH" = (,#$(tcllibpath)))
                `("WISH" = (,#$(file-append tk-desktop "/bin/wish")))
                `("VELES_DESKTOP_DIR" = (,#$desktop))
                `("VELES_LOCALES_DIR"
                  = (,(string-append #$output "/share/veles/locales")))
                `("VELES_TCL_LSP" = (,(string-append #$tcl-lsp "/bin/tcl-lsp")))
                `("PATH" ":" prefix
                  ,(map (cut string-append <> "/bin")
                        (list #$git #$openssh #$tcl-8.6.16 #$ripgrep
                              ;; The decoders lib/media.tcl shells out to.
                              #$libwebp-sans-gl #$resvg
                              #$libheif-sans-pixbuf))))))
          (add-after 'wrap 'check-installation
            (lambda _
              (setenv "VELES_OUT" #$output)
              (setenv "VELES_TCL_LSP" (string-append #$tcl-lsp "/bin/tcl-lsp"))
              (invoke "bash" "-c" #$%installation-check))))))
    (native-inputs
     (list rust
           (list rust "cargo")
           pkg-config
           clang
           ;; The memory store and search_files shell out to these, and
           ;; the podman runner's test runs setsid (the Nix build's
           ;; nativeBuildInputs, for the tests check).
           git
           ripgrep
           util-linux))
    (inputs
     (list bash-minimal
           openssl
           zlib
           lz4
           libiconv
           ncurses
           sqlite
           tcl-8.6.16
           tk-8.6.16
           tk-desktop
           tcllib
           tclcurl
           tkimg
           libwebp-sans-gl
           resvg
           libheif-sans-pixbuf
           openssh
           nss-certs
           veles-racket-runtime
           ecl))
    (supported-systems '("x86_64-linux"))
    (home-page "https://github.com/77787777778777/veles")
    (synopsis "Rust core and Tcl scripting AI agent framework")
    (description
     "Veles Agent is an AI agent framework with a Rust core, Tcl scripting,
in-process modules and process plugins, and a Tcl/Tk desktop.")
    (license license:agpl3)))

(define (veles-with-modules base modules)
  "Return BASE, a package of make-veles-agent, with the Rust overlay modules
MODULES, a list of (NAME . DIRECTORY) pairs, built inside its cargo
invocation as crates/overlay-NAME (the Nix flake's lib.velesWithModules).
Each DIRECTORY is a crate whose 'veles-runtime = { workspace = true }'
resolves to the workspace's, and which uses only crates of its Cargo.lock."
  (for-each (match-lambda
              ((name . _)
               (unless (string-match "^[a-z][a-z0-9-]*$" name)
                 (error "veles-with-modules: the module name must be \
lowercase letters, digits and '-', starting with a letter:" name))))
            modules)
  (package
    (inherit base)
    (name "veles-agent-with-overlays")
    (arguments
     (substitute-keyword-arguments (package-arguments base)
       ((#:phases phases)
        #~(modify-phases #$phases
            (add-after 'unpack 'add-overlay-modules
              (lambda _
                (for-each
                 (match-lambda
                   ((name directory)
                    (let ((crate (string-append "crates/overlay-" name)))
                      (copy-recursively directory crate)
                      (for-each (lambda (file)
                                  (false-if-exception
                                   (make-file-writable file)))
                                (find-files crate))
                      ;; substitute* sees each line with its newline.
                      (substitute* "Cargo.toml"
                        (("^members = \\[" all)
                         (string-append all "\n    \"" crate "\",")))
                      (unless (string-contains
                               (call-with-input-file "Cargo.toml"
                                 (@ (ice-9 textual-ports) get-string-all))
                               (string-append "\"" crate "\""))
                        (error "no overlay member in Cargo.toml" crate)))))
                 (list #$@(map (match-lambda
                                 ((name . directory)
                                  #~(list #$name #$directory)))
                               modules)))))
            (add-after 'configure 'lock-overlay-modules
              (lambda _
                ;; The overlays' own lock entries: path crates only,
                ;; offline, against the vendored crates of this lock.
                (unless (zero? (system* "cargo" "update" "--workspace"
                                        "--offline"))
                  (error "veles overlay: a module depends on a crate this \
Cargo.lock does not have.  An overlay may use only veles-runtime's \
re-exports and crates the lock already has."))))))))))

;;;
;;; The desktop.
;;;

(define* (make-veles-desktop desktop #:key version)
  "Return the launcher of the Tcl/Tk desktop in DESKTOP, a directory (the
Nix flake's packages.veles-desktop)."
  (package
    (name "veles-desktop")
    (version version)
    (source #f)
    (build-system trivial-build-system)
    (arguments
     (list
      #:modules '((guix build utils))
      #:builder
      #~(begin
          (use-modules (guix build utils) (ice-9 ftw) (ice-9 match)
                       (srfi srfi-26))
          (let ((program (string-append #$output "/bin/veles-desktop")))
            (mkdir-p (dirname program))
            (call-with-output-file program
              (lambda (port)
                (format port "#!~a
export TCL_LIBRARY=~s
export TK_LIBRARY=~s
export TCLLIBPATH=~s
export VELES_DESKTOP_DIR=~s
# UTF-8, so that Tcl's system encoding is Unicode.
export LANG=C.UTF-8 LC_ALL=C.UTF-8
# dwebp, resvg and heif-dec, which lib/media.tcl shells out to.
export PATH=~s${PATH:+:$PATH}
exec ~s ~s \"$@\"~%"
                        #$(file-append bash-minimal "/bin/bash")
                        #$(file-append tcl-8.6.16 "/lib/tcl8.6")
                        #$(file-append tk-desktop "/lib/tk8.6")
                        #$(tcllibpath)
                        #$desktop
                        (string-join
                         (list #$(file-append libwebp-sans-gl "/bin")
                               #$(file-append resvg "/bin")
                               #$(file-append libheif-sans-pixbuf "/bin"))
                         ":")
                        #$(file-append tk-desktop "/bin/wish")
                        (string-append #$desktop "/main.tcl"))))
            (chmod program #o555)))))
    (supported-systems '("x86_64-linux"))
    (home-page "https://github.com/77787777778777/veles")
    (synopsis "Tcl/Tk desktop of Veles Agent")
    (description
     "The desktop of Veles Agent: chat sessions, the gateway's state and its
tools, in Tk with Chinese and Japanese line breaks.")
    (license license:agpl3)))

;;;
;;; Process plugins: one static executable each.
;;;

(define (triple-environment-name triple)
  ;; CARGO_TARGET_<TRIPLE>_LINKER's middle part, on the build side.
  #~(string-upcase (string-map (lambda (c) (if (char=? c #\-) #\_ c))
                               #$triple)))

(define* (make-veles-process-plugin #:key crate name (binary crate)
                                    source cargo-lock version)
  "Return the process plugin NAME, the executable BINARY of the package
CRATE of the workspace in SOURCE, as one static musl executable installed as
a bundle carries it: lib/veles/plugins/NAME/ with its plugin.toml (the Nix
flake's staticPlugin).  It is built with the Rust release of the Nix flake's
toolchain and the musl standard library from goonix-toolchains, and linked
by that toolchain's rust-lld against the musl the standard library carries.
The C a plugin links (ring's, and since 0.3.1 AWS-LC's: veles-types' tls
feature puts rustls' aws-lc-rs provider in veles-atproto, PLAN-pq.md D5) is
compiled against musl's headers by musl's own gcc wrapper, musl-gcc, handed
to the cc crate as CC_<target>: objects compiled against glibc's headers
name symbols only glibc has (C23's __isoc23_strtol), which rust-lld cannot
resolve against musl.  The kernel's headers still come from the search path
the build's inputs set, after musl's.  Build scripts run on the host with
gcc."
  (define manifest-name name)
  (define vendor (veles-cargo-vendor cargo-lock))
  (define configuration (cargo-vendor-configuration vendor cargo-lock))
  (define musl
    (string-append (match (string-split (%current-system) #\-)
                     ((cpu . _) cpu))
                   "-unknown-linux-musl"))
  (define toolchain
    (rust-toolchain "1.98.1" #:profile 'minimal #:targets (list musl)))
  ;; The cc crate's name for the target: the triple with underscores.
  (define musl-variable
    (string-map (lambda (c) (if (char=? c #\-) #\_ c)) musl))

  (package
    (name crate)
    (version version)
    (source source)
    (build-system gnu-build-system)
    (arguments
     (list
      #:tests? #f
      ;; As the Nix build: nothing to fix up in a static executable.
      #:strip-binaries? #f
      #:modules '((guix build gnu-build-system)
                  (guix build utils)
                  (ice-9 match)
                  (ice-9 regex))
      #:disallowed-references (list toolchain vendor)
      #:phases
      #~(modify-phases %standard-phases
          (delete 'bootstrap)
          (replace 'configure
            (lambda args
              (apply #$(cargo-configure vendor configuration) args)
              ;; Upstream's rustc links with cc, which a build has not: the
              ;; build scripts, for the host, with gcc; the plugin with the
              ;; toolchain's rust-lld.
              (setenv (string-append "CARGO_TARGET_"
                                     #$(triple-environment-name (rust-triple))
                                     "_LINKER")
                      "gcc")
              (setenv (string-append "CARGO_TARGET_"
                                     #$(triple-environment-name musl)
                                     "_LINKER")
                      (string-append #$toolchain "/lib/rustlib/"
                                     #$(rust-triple) "/bin/rust-lld"))
              ;; The plugin's own C, for musl: musl-gcc is gcc with musl's
              ;; headers in place of glibc's.  CC stays gcc, for the build
              ;; scripts.  aws-lc-sys then takes its cc builder and the
              ;; bindings it ships for this target; "0" makes it fail
              ;; rather than look for cmake, which this build has not.
              ;; By file name, not as an input: an input would put musl's
              ;; lib and include on the search paths, and the build scripts'
              ;; -lc would then find musl's libc.
              (setenv #$(string-append "CC_" musl-variable)
                      #$(file-append libc:musl "/bin/musl-gcc"))
              (setenv #$(string-append "AR_" musl-variable) "ar")
              (setenv "AWS_LC_SYS_CMAKE_BUILDER" "0")))
          (replace 'build
            (lambda* (#:key parallel-build? #:allow-other-keys)
              (invoke "cargo" "build" "--offline" "--locked"
                      "-j" (number->string
                            (if parallel-build? (parallel-job-count) 1))
                      "--release" "--target" #$musl "-p" #$crate)))
          (delete 'check)
          (replace 'install
            (lambda _
              ;; <prefix>/lib/veles/plugins/NAME/, the gateway's last
              ;; discovery root (pluginhost::default_roots).
              (let* ((directory (string-append #$output "/lib/veles/plugins/"
                                                #$manifest-name))
                     (program (string-append directory "/" #$binary)))
                (mkdir-p directory)
                (copy-file (string-append "target/" #$musl "/release/"
                                          #$binary)
                           program)
                ;; The static executable is its whole runtime; the store
                ;; file names it has (std's sources, by panic locations)
                ;; are not opened and must not keep the toolchain alive.
                (remove-store-references program)
                (chmod program #o755)
                (call-with-output-file (string-append directory "/plugin.toml")
                  (lambda (port)
                    (format port "name = ~s~%kind = \"process\"~%entry = ~s~%"
                            #$manifest-name #$binary)))
                (mkdir-p (string-append #$output "/bin"))
                (symlink (string-append "../lib/veles/plugins/" #$manifest-name "/"
                                        #$binary)
                         (string-append #$output "/bin/" #$binary)))))
          (add-after 'install 'check-plugin
            (lambda _
              ;; Static: no program interpreter and no shared library; and
              ;; it runs, and knows its own name.
              ;; NAME is the plugin's manifest name, not its crate or binary
              ;; name.  Echo's binary is veles-plugin-echo but its name is
              ;; echo; atproto's binary is veles-plugin-atproto.
              (invoke "bash" "-c" "
f=$0
if readelf -lW \"$f\" | grep -q INTERP; then
  echo \"$f has a program interpreter: not static\" >&2; exit 1
fi
if readelf -dW \"$f\" | grep -q NEEDED; then
  echo \"$f needs shared libraries: not static\" >&2; exit 1
fi
if ! description=$(\"$f\" --describe); then
  echo \"$f --describe failed\" >&2; exit 1
fi
if ! jq -e --arg expected \"$1\" '.name == $expected and .protocol == 1' \\
     <<<\"$description\" >/dev/null; then
  echo \"$f --describe does not name $1 with protocol 1\" >&2; exit 1
fi"
                      (string-append #$output "/lib/veles/plugins/" #$manifest-name
                                     "/" #$binary)
                      #$manifest-name))))))
    (native-inputs (list toolchain jq))


    (supported-systems (package-supported-systems toolchain))
    (home-page "https://github.com/77787777778777/veles")
    (synopsis (string-append "The " name " process plugin of Veles Agent"))

    (description
     (string-append "The " name " process plugin of Veles Agent, one static
executable."))
    (license license:agpl3)))

;;;
;;; Checks.
;;;

;; Run COMMAND, a list, through bash with its output in the file LOG as well
;; as on the build log; fail when it fails.
(define (logged-command log command)
  #~(apply invoke "bash" "-c" "set -o pipefail; \"${@:2}\" 2>&1 | tee \"$1\""
           "bash" #$log #$command))

(define (cargo-check base name check-inputs build)
  "Return a variant of BASE with the native inputs CHECK-INPUTS that runs BUILD, a
G-expression for a phase, in place of its build, and installs only what BUILD
writes."
  (package
    (inherit base)
    (name name)
    (arguments
     (substitute-keyword-arguments (package-arguments base)
       ((#:disallowed-references _ #f) '())
       ((#:phases phases)
        #~(modify-phases #$phases
            (replace 'build #$build)
            (replace 'install (lambda _ #t))
            (delete 'remove-toolchain-references)
            (delete 'check-gateway-links)
            (delete 'wrap)
            (delete 'check-installation)))))
    (native-inputs check-inputs)))

(define (veles-clippy-check base)
  "cargo clippy over the whole workspace with warnings denied, in the build
environment of BASE, after BASE (the Nix flake's checks.clippy: one
heavy build at a time)."
  (cargo-check
   base "veles-agent-clippy"
   (modify-inputs (package-native-inputs base)
     (prepend (list rust "tools")))
   #~(lambda* (#:key parallel-build? #:allow-other-keys)
       (setenv "VELES_CHECK_AFTER" #$base)
       (mkdir-p #$output)
       #$(logged-command
          #~(string-append #$output "/clippy.log")
          #~(list "cargo" "clippy" "--offline" "--workspace" "--all-targets"
                  "--all-features"
                  "-j" (number->string
                        (if parallel-build? (parallel-job-count) 1))
                  "--" "-D" "warnings")))))

(define* (veles-tests-check base #:key after tcl-lsp (shell-root #f))
  "The test suite as scripts/precommit.sh runs it (the dev profile, no
LTO), in the build environment of BASE, after AFTER (the Nix flake's
checks.tests).  TCL-LSP is the language server the real-server tests use."
  (cargo-check
   base "veles-agent-tests"
   (modify-inputs (package-native-inputs base)
     (prepend bash tzdata))
   #~(lambda* (#:key parallel-build? #:allow-other-keys)
       (define jobs
         (number->string (if parallel-build? (parallel-job-count) 1)))
       (setenv "VELES_CHECK_AFTER" #$after)
       ;; An absolute TZif path, which Chrono reads in the sandbox.
       (setenv "VELES_TEST_TZDIR" #$(file-append tzdata "/share/zoneinfo"))
       ;; The shipped tcl-lsp, as the gateway finds it; required.
       (setenv "VELES_TCL_LSP" (string-append #$tcl-lsp "/bin/tcl-lsp"))
       (setenv "VELES_TEST_LSP_REQUIRE" "tcl-lsp")
       (mkdir-p #$output)
       ;; The cdylibs tests/plugin_so.rs loads, first: cargo gives no order
       ;; to a sibling with no dependency edge.
       (invoke "cargo" "build" "-p" "veles-plugin-sample-so"
               "-p" "veles-plugin-badabi-so" "-p" "veles-plugin-anthropic-so"
               "-p" "veles-plugin-echo" "--offline" "-j" jobs)
       ;; The device-bridge test runs the desktop's api.tcl, with tcllib's
       ;; json.
       (setenv "TCLLIBPATH" #$(tcllibpath))
       ;; Scratch homes and stores in RAM, as the local gate has them.
       (when (and (file-exists? "/dev/shm") (access? "/dev/shm" W_OK))
         (mkdir-p "/dev/shm/veles-tests")
         (setenv "TMPDIR" "/dev/shm/veles-tests"))
       (invoke "cargo" "test" "--workspace" "--exclude" "veles-runtime"
               "--all-features" "--offline" "-j" jobs "--no-run")
       ;; A private user/mount namespace supplies /bin/sh without proot's
       ;; ptrace mediation.  The tests still exercise the kernel's exec,
       ;; /proc/self/exe and ETXTBSY semantics.  --no-fail-fast keeps every
       ;; red test binary in the log, as scripts/precommit.sh does.
       #$(logged-command
          #~(string-append #$output "/cargo-test.log")
          #~(append
             (if #$shell-root (list #$shell-root) '())
             (list "cargo" "test" "--workspace" "--exclude" "veles-runtime"
                   "--all-features" "--offline" "-j" jobs "--no-fail-fast"
                   "--" (string-append "--test-threads=" jobs)))))))

(define (shell-test-root)
  "Run the command that follows with /bin/sh available in a private mount
namespace.  Bubblewrap preserves the build user's UID and the existing
/proc and process tree; it does not create a PID namespace or a new session.
The daemon's root is read-only and has no /bin, so bwrap assembles a root
and binds the real shell at /bin/sh.  This replaces proot's ptrace mediation,
which changed the Rust tests' exec/ETXTBSY semantics."
  (list
   (program-file
    "veles-test-shell-root"
    #~(begin
        (use-modules (ice-9 match) (ice-9 ftw) (srfi srfi-1))
        (define (root-entries)
          (filter (lambda (p)
                    (and (not (member p '("/dev" "/proc" "/bin")))
                         (file-exists? p)))
                  (map (lambda (name) (string-append "/" name))
                       (scandir "/" (lambda (name)
                                      (not (member name '("." ".."))))))))
        (define argv
          (append
           (list #$(file-append bubblewrap "/bin/bwrap")
                 "--dev-bind" "/dev" "/dev"
                 "--bind" "/proc" "/proc")
           (append-map (lambda (p) (list "--bind" p p)) (root-entries))
           (list "--ro-bind" #$(file-append bash-minimal "/bin/bash")
                 "/bin/sh" "--chdir" (getcwd))))
        (match (command-line)
          ((program . command)
           (let ((status (apply system* (append argv command))))
             (unless (zero? status)
               ;; system* returns wait(2)'s encoded status.  Exiting with
               ;; 256 would wrap to zero and turn a failed suite green.
               (exit (let ((code (logand (ash status -8) 255)))
                       (if (zero? code) 1 code)))))))))))

(define (veles-rustfmt-check source)
  "cargo fmt --all --check over SOURCE (the Nix flake's checks.rustfmt)."
  (computed-file "veles-rustfmt"
    (with-imported-modules '((guix build utils))
      #~(begin
          (use-modules (guix build utils))
          (setenv "HOME" (getcwd))
          (setenv "PATH" (string-append #$rust "/bin:" #$rust:cargo "/bin:"
                                        #$rust:tools "/bin"))
          (copy-recursively #$source "src")
          (for-each (lambda (file)
                      ;; The crates' LICENSE links lead out of the tree.
                      (false-if-exception (make-file-writable file)))
                    (find-files "src"))
          (with-directory-excursion "src"
            (invoke "cargo" "fmt" "--all" "--check"))
          (mkdir #$output)))))

(define* (veles-tcl-desktop-check tree #:key (shell-root #f))
  "The desktop's Tcl/Tk suites on a throwaway Xvfb, each required to report
a clean tally (the Nix flake's checks.tcl-desktop).  TREE has veles-desktop,
scripts, browser-extension, the Rust sources the suites read, the GNSS
patch and flake.nix, at their places in the repository.  SHELL-ROOT is the
single program path returned by shell-test-root, evaluated by the caller."
  (computed-file "veles-tcl-tests"
    (with-imported-modules '((guix build utils))
      #~(begin
          (use-modules (guix build utils) (ice-9 ftw) (ice-9 match)
                       (srfi srfi-26))
          (setenv "PATH"
                  (string-join
                   (map (lambda (package) (string-append package "/bin"))
                        (list #$tk-desktop #$tcl-8.6.16 #$xorg-server
                              #$node-lts #$libwebp-sans-gl #$resvg
                              #$libheif-sans-pixbuf
                              #$coreutils #$grep #$sed #$bash-minimal))
                   ":"))
          (copy-recursively #$(file-append tree "/veles-desktop") "desktop")
          (for-each (lambda (directory)
                      (copy-recursively (string-append #$tree "/" directory)
                                        directory))
                    '("scripts" "browser-extension" "crates" "android"))
          (copy-file (string-append #$tree "/flake.nix") "flake.nix")
          (for-each (lambda (file)
                      ;; The crates' LICENSE links lead out of the tree.
                      (false-if-exception (make-file-writable file)))
                    (find-files "."))
          ;; The sandbox has no fonts: Noto, as in the Nix check, and
          ;; nothing else.
          (call-with-output-file "fonts.conf"
            (lambda (port)
              (format port "<?xml version=\"1.0\"?>
<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">
<fontconfig>
  <dir>~a/share/fonts</dir>
  <cachedir>~a/fccache</cachedir>
</fontconfig>~%"
                      #$font-google-noto (getcwd))))
          (setenv "FONTCONFIG_FILE" (string-append (getcwd) "/fonts.conf"))
          (setenv "HOME" (getcwd))
          (setenv "TCL_LIBRARY" #$(file-append tcl-8.6.16 "/lib/tcl8.6"))
          (setenv "TK_LIBRARY" #$(file-append tk-desktop "/lib/tk8.6"))
          (setenv "TCLLIBPATH" #$(tcllibpath))
          ;; UTF-8, or Tcl decodes the catalogs as iso8859-1.
          (setenv "LANG" "C.UTF-8")
          (setenv "LC_ALL" "C.UTF-8")
          (mkdir #$output)
          (setenv "VELES_TCL_OUTPUT" #$output)
          (call-with-output-file "run-tcl-check.sh"
            (lambda (port)
              (display "
set -e
node --check browser-extension/background.js
node --check browser-extension/popup.js
node browser-extension/popup-test.cjs
node browser-extension/background-test.cjs
# The suites of scripts/tcl_tests.sh, which checks that its list is the
# Nix flake's and that every suite file is in it.
suites=$(sed -n 's/^TESTS=\"\\(.*\\)\"$/\\1/p' scripts/tcl_tests.sh)
[ -n \"$suites\" ] || { echo 'no TESTS in scripts/tcl_tests.sh' >&2; exit 1; }
Xvfb :99 -screen 0 1024x768x24 &
xvfb_pid=$!
trap 'kill $xvfb_pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do
  [ -e /tmp/.X11-unix/X99 ] && break
  sleep 0.1
done
export DISPLAY=:99 XVFB_RUNNING=1
# wish exits 0 even when the script fails: each suite's tally decides.
# Run every suite so one failure cannot hide the suites after it.
failures=0
for file in $suites; do
  suite=$(basename $file .tcl)
  if wish desktop/lib/$suite.tcl > $suite.log 2>&1; then
    wish_status=0
  else
    wish_status=$?
  fi
  cat $suite.log
  if [ $wish_status -ne 0 ]; then
    echo \"FAIL: $suite's wish exited $wish_status\" >&2
    failures=$((failures + 1))
  fi
  if ! grep -qE \"^$suite: [0-9]+ passed, 0 failed\" $suite.log; then
    echo \"FAIL: $suite did not report a clean tally\" >&2
    failures=$((failures + 1))
  fi
done
cp ./*.log \"$VELES_TCL_OUTPUT\"/
if [ $failures -ne 0 ]; then
  echo \"FAIL: $failures Tcl suite failure(s)\" >&2
  exit 1
fi" port)))
          (chmod "run-tcl-check.sh" #o555)
          (if #$shell-root
              (invoke #$shell-root #$(file-append bash-minimal "/bin/bash")
                      "--norc" "run-tcl-check.sh")
              (invoke #$(file-append bash-minimal "/bin/bash") "--norc"
                      "run-tcl-check.sh"))))))

(define (veles-pitfall-check tree script)
  "Pitfall numbers are used once each, and HANDOFF.md names none that does
not exist (the Nix flake's checks.pitfall-numbers).  TREE has HANDOFF.md and
docs/issues/pitfalls, or is #f in a public export, which has neither."
  (computed-file "veles-pitfall-numbers"
    (if tree
        #~(begin
            (unless (zero? (system* #$(file-append tcl-8.6.16 "/bin/tclsh")
                                    #$script #$tree))
              (error "check-pitfall-numbers.tcl failed"))
            (mkdir #$output))
        #~(begin
            (display "no pitfall records in this tree (a public export): \
nothing to check\n")
            (mkdir #$output)))))

;;;
;;; AndroWish: the sources the Android app is built from, and the check of
;;; its SDL text input on the host.
;;;

(define %androwish-version "8e9d986cd1")

(define (veles-androwish-source patches kinsoku)
  "Return AndroWish's sources, the parts the Android build takes, with
PATCHES (android/androwish's, in the Nix flake's order) and KINSOKU (Tk's
line breaks) applied to its sdl2tk."
  (define tarball
    (origin
      (method url-fetch)
      (uri (string-append "https://androwish.org/download/androwish-"
                          %androwish-version ".tar.gz"))
      (sha256
       (base32 "1p546z0n701b3581aq06mqk3f2sayli0li1p8mnsgfbic82qgw58"))))

  (computed-file (string-append "androwish-src-" %androwish-version)
    (with-imported-modules '((guix build utils))
      #~(begin
          (use-modules (guix build utils))
          (setenv "PATH" (string-join (map (lambda (package)
                                             (string-append package "/bin"))
                                           (list #+tar #+gzip #+patch #+grep))
                                      ":"))
          (mkdir #$output)
          (apply invoke "tar" "xzf" #+tarball "-C" #$output
                 "--strip-components=1"
                 (map (lambda (part)
                        (string-append "androwish-" #$%androwish-version "/"
                                       part))
                      '("license.terms" "src" "shortcut26/src"
                        "jni/Android.mk" "jni/tcl" "jni/SDL2" "jni/freetype"
                        "jni/sdl2tk" "jni/libsonivox" "jni/src")))
          (for-each (lambda (patch)
                      (invoke "patch" "-d" #$output "-p1" "-i" patch))
                    (list #$@patches))
          (invoke "patch" "-d" (string-append #$output "/jni/sdl2tk") "-p1"
                  "-i" #$kinsoku)
          ;; targetSdk >= 31: a GpsStatus registration throws at onCreate.
          (when (zero? (system* "grep" "-q"
                                "addGpsStatusListener\\|GpsStatus\\.NmeaListener"
                                (string-append
                                 #$output "/src/tk/tcl/wish/AndroWish.java")))
            (error "AndroWish.java still uses GpsStatus APIs \
(gnss-status.patch)"))))))

(define (veles-androwish-sdl-textinput-check androwish harness)
  "The real SDL_SendKeyboardText of ANDROWISH's patched SDL2, driven on the
host by HARNESS with the event queue stubbed: a paste arrives whole (the Nix
flake's checks.androwish-sdl-textinput).  The log is in harness.log."
  (package
    (name "androwish-sdl-textinput")
    (version %androwish-version)
    (source #f)
    (build-system gnu-build-system)
    (arguments
     (list
      #:phases
      #~(modify-phases %standard-phases
          (delete 'unpack)
          (delete 'configure)
          (replace 'build
            (lambda _
              (let ((sdl (string-append #$androwish "/jni/SDL2")))
                (invoke "gcc" "-w" "-O0"
                        (string-append "-I" sdl "/include")
                        (string-append "-I" sdl "/src")
                        "-o" "harness" #$harness
                        (string-append sdl "/src/events/SDL_keyboard.c")
                        (string-append sdl "/src/stdlib/SDL_string.c")
                        "-Wl,--unresolved-symbols=ignore-all"))))
          (delete 'check)
          (replace 'install
            (lambda _
              (mkdir-p #$output)
              (invoke "bash" "-c"
                      "set -o pipefail; ./harness | tee \"$0\""
                      (string-append #$output "/harness.log")))))))
    (home-page "https://androwish.org")
    (synopsis "Check of AndroWish's SDL text input")
    (description "The check that a paste on the phone arrives whole.")
    (license license:agpl3)))
