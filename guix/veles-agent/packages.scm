;;; The goonix packages of veles-agent that goonix itself does not have, used
;;; by ../../flake.scm, and the package that gives the development shell the
;;; variables of the Nix flake's devShells.default.

(define-module (veles-agent packages)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module (guix download)
  #:use-module (guix git-download)
  #:use-module (guix utils)
  #:use-module (guix search-paths)
  #:use-module (guix build-system gnu)
  #:use-module (guix build-system trivial)
  #:use-module ((guix licenses) #:prefix license:)
  #:use-module (gnu packages base)
  #:use-module (gnu packages bash)
  #:use-module (gnu packages compression)
  #:use-module (gnu packages curl)
  #:use-module (gnu packages elf)
  #:use-module (gnu packages fonts)
  #:use-module (gnu packages fontutils)
  #:use-module (gnu packages gcc)
  #:use-module (gnu packages image)
  #:use-module (gnu packages lisp)
  #:use-module (gnu packages llvm)
  #:use-module (gnu packages node)
  #:use-module (gnu packages node-xyz)
  #:use-module ((gnu packages containers) #:select (podman))
  #:use-module (gnu packages racket)
  #:use-module (gnu packages tcl)
  #:use-module (gnu packages video)
  #:use-module (gnu packages xorg)
  #:use-module (toolchains rust)
  #:use-module (toolchains binary)
  #:use-module (ice-9 match)
  #:export (tcl-8.6.16
            tk-8.6.16
            tk-desktop
            tclcurl
            tkimg
            ecl-26.5.5
            veles-ecl-runtime
            veles-racket-runtime
            rust-analyzer-nightly
            cosign
            typescript-language-server
            podman-remote
            podman-remote-check
            libwebp-sans-gl
            libde265-sans-sdl
            libheif-sans-pixbuf
            tcltk-source
            veles-shell-variables
            veles-pool-env
            unifont-source))

(define (tcl-library-directory tcl)
  (string-append "lib/tcl" (version-major+minor (package-version tcl))))

(define (tk-library-directory tk)
  (string-append "lib/tk" (version-major+minor (package-version tk))))

;;;
;;; Tcl and Tk.
;;;

;; The Tcl/Tk 8.6 release of the Nix flake's nixpkgs (goonix has 8.6.12).
;; These are the definitions of tcl-lsp's goonix flake, so that both flakes
;; build the same Tcl.
(define tcl-8.6.16
  (package
    (inherit tcl)
    (version "8.6.16")
    (source
     (origin
       (inherit (package-source tcl))
       (uri (string-append "mirror://sourceforge/tcl/Tcl/" version
                           "/tcl" version "-src.tar.gz"))
       (sha256
        (base32 "198l5bf0njsy4vv7m1d5mxbngbf7nxck0mgv5qk3riki2yk8zjwi"))))))

(define tk-8.6.16
  (package
    (inherit tk)
    (version "8.6.16")
    (source
     (origin
       (inherit (package-source tk))
       (uri (string-append "mirror://sourceforge/tcl/Tcl/"
                           (version-prefix version 3) "/tk"
                           version "-src.tar.gz"))
       (sha256
        (base32 "1zp5lw2c973h7hbhhlj0mbbz4kcrx06w3hsbv2ck0jsxaz9r97xy"))
       (patches (list (local-file "patches/tk-8.6.13-find-library.patch")))))
    (inputs (modify-inputs (package-inputs tk)
              (replace "tcl" tcl-8.6.16)))))

;; The desktop's Tk, the Nix flake's tkDesktop: Chinese and Japanese line
;; breaks (nix/tk-kinsoku.patch, which AndroWish's sdl2tk takes too).
(define tk-desktop
  (package
    (inherit tk-8.6.16)
    (name "tk-desktop")
    (source
     (origin
       (inherit (package-source tk-8.6.16))
       (patches (list (local-file "patches/tk-8.6.13-find-library.patch")
                      (local-file "../../nix/tk-kinsoku.patch")))))
    (synopsis "Tk with Chinese and Japanese line breaks")))

;; TclCurl, Tcl's binding of libcurl, as nixpkgs builds it: a TEA extension,
;; configured against Tcl (the definition of slopdrop's goonix flake, with
;; this Tcl).
(define tclcurl
  (package
    (name "tclcurl")
    (version "7.22.1")
    (source
     (origin
       (method git-fetch)
       (uri (git-reference
             (url "https://github.com/flightaware/tclcurl-fa")
             (commit (string-append "v" version))))
       (file-name (git-file-name name version))
       (sha256
        (base32 "1i1h3fryhml8aclzcxnhbn6h640qdi68alj0fbvnbg5a53wqy2sx"))))
    (build-system gnu-build-system)
    (arguments
     (list
      #:tests? #f                       ;the tests fetch from the network
      #:configure-flags
      #~(list (string-append "--with-tcl=" #$tcl-8.6.16 "/lib")
              (string-append "--with-tclinclude=" #$tcl-8.6.16 "/include")
              ;; Or TEA installs into Tcl's own lib directory.
              (string-append "--exec-prefix=" #$output)
              "--enable-stubs")))
    (inputs (list curl tcl-8.6.16))
    (home-page "https://github.com/flightaware/tclcurl-fa")
    (synopsis "Tcl interface to libcurl")
    (description
     "TclCurl gives Tcl programs the libcurl library, to fetch and send files
over the protocols libcurl knows.")
    (license license:tcl/tk)))

;; tkimg (the Img package): the JPEG, TIFF, BMP, ICO, PCX, TGA and XPM
;; readers of the desktop's photos.  A TEA extension with its own copies of
;; libjpeg, libpng, libtiff and zlib, as nixpkgs builds it.
(define tkimg
  (package
    (name "tkimg")
    (version "2.1.1")
    (source
     (origin
       (method url-fetch)
       ;; The release is in a directory of its own, "tkimg 2.1.1"; the
       ;; second address is SourceForge's shortcut to it.
       (uri (list (string-append "mirror://sourceforge/tkimg/tkimg/"
                                 (version-major+minor version) "/tkimg%20"
                                 version "/Img-" version ".tar.gz")
                  (string-append "https://downloads.sourceforge.net/tkimg/tkimg/Img-"
                                 version ".tar.gz")))
       (sha256
        (base32 "0kz3k98f4962b99j8rvlbyg9xn5n1rj6cgk6706clw64hslfyh8f"))))
    (build-system gnu-build-system)
    (arguments
     (list
      #:tests? #f                       ;they need an X server
      #:configure-flags
      #~(list (string-append "--with-tcl=" #$tcl-8.6.16 "/lib")
              (string-append "--with-tk=" #$tk-8.6.16 "/lib")
              (string-append "--with-tkinclude=" #$tk-8.6.16 "/include")
              ;; Or TEA installs into Tcl's own lib directory.
              (string-append "--exec-prefix=" #$output))))
    ;; tcllib's dtplite writes the manual pages.
    (native-inputs (list tcllib tcl-8.6.16))
    (inputs (list libx11 tcl-8.6.16 tk-8.6.16 zlib))
    (home-page "https://sourceforge.net/projects/tkimg/")
    (synopsis "More image formats for Tk")
    (description
     "The Img package adds image formats to Tk's photo images: BMP, GIF, ICO,
JPEG, PCX, PNG, PPM, PS, SGI, Sun, TGA, TIFF, XBM and XPM.")
    (license license:bsd-3)))

;;;
;;; The script hosts: ECL and Racket CS.
;;;

(define %ecl-version "26.5.5")

;; The ECL of the Nix flake's nixpkgs: crates/veles-lang-lisp declares
;; ECL 26.5.5's structures by hand and its tests check the version.
;; goonix's ecl (24.5.10) with that release's source; its own ASDF is kept,
;; as in nixpkgs.  ECL's test suite is left out: it is upstream's, and the
;; engine's tests cover what veles uses.
(define ecl-26.5.5
  (package
    (inherit ecl)
    (version %ecl-version)
    (source
     (origin
       (method url-fetch)
       (uri (string-append
             "https://ecl.common-lisp.dev/static/files/release/ecl-"
             version ".tgz"))
       (sha256
        (base32 "0d9lcgqmgfy37hn7ib8xmav5vv2z7v8lyjd3vmckxdy5m36mn6m0"))))
    (arguments
     (substitute-keyword-arguments (package-arguments ecl)
       ((#:tests? _ #t) #f)
       ((#:phases phases)
        `(modify-phases ,phases
           (delete 'replace-asdf)
           (delete 'fix-path-to-ecl)
           (delete 'check)
           ;; goonix's phase names its own version's directory.
           (replace 'remove-build-stamp
             (lambda* (#:key outputs #:allow-other-keys)
               (let ((stamp (string-append (assoc-ref outputs "out")
                                           "/lib/ecl-" ,%ecl-version
                                           "/build-stamp")))
                 (when (file-exists? stamp)
                   (delete-file stamp)))))))))))

;; An ECL install for embedding, not for compiling Lisp to C: libecl, its
;; headers, encodings, help and bytecode-loadable contribs.  The compiler,
;; Quicklisp and curl contribs are omitted as in the Nix flake's eclRuntime.
;; The engine sets ECLDIR before cl_boot, so libecl's build-time ECLDIR and
;; the headers' build-directory references must not retain the full package.
(define veles-ecl-runtime
  (computed-file
   (string-append "veles-ecl-runtime-" %ecl-version)
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils) (ice-9 ftw) (ice-9 regex)
                      (ice-9 popen) (ice-9 rdelim) (srfi srfi-1)
                      (srfi srfi-26))
         (let* ((source #$ecl-26.5.5)
                (libdir (string-append source "/lib/ecl-" #$%ecl-version))
                (outlib (string-append #$output "/lib/ecl-" #$%ecl-version)))
           (mkdir-p outlib)
           (for-each
            (lambda (name)
              (let* ((from (string-append source "/lib/" name))
                     (to (string-append #$output "/lib/" name)))
                (if (eq? 'symlink (stat:type (lstat from)))
                    (symlink (readlink from) to)
                    (copy-file from to))))
            (cons "libecl.so"
                  (map basename
                       (find-files (string-append source "/lib")
                                   "^libecl\\.so\\."))))
           (copy-recursively (string-append source "/include")
                             (string-append #$output "/include"))
           (copy-recursively (string-append libdir "/encodings")
                             (string-append outlib "/encodings"))
           (copy-file (string-append libdir "/help.doc")
                      (string-append outlib "/help.doc"))
           (for-each
            (lambda (file)
              (let* ((base (basename file ".fas"))
                     (from (string-append libdir "/" file)))
                (unless (member base '("cmp" "ecl-quicklisp" "ecl-curl"))
                  (copy-file from (string-append outlib "/" file))
                  (let ((asd (string-append libdir "/" base ".asd")))
                    (when (file-exists? asd)
                      (copy-file asd
                                 (string-append outlib "/" base ".asd")))))))
            (scandir libdir (cut string-suffix? ".fas" <>)))
           ;; Store file names are equal-length-patched, as for the Rust
           ;; toolchain: no padding changes an ELF section's layout.  ECLDIR
           ;; selects this output at run time; the compiler is deliberately
           ;; unavailable in the embedded runtime.
           (for-each
            (lambda (file)
              (chmod file (logior (stat:mode (stat file)) #o200)))
            (find-files #$output (lambda (_ stat)
                                   (eq? 'regular (stat:type stat)))))
           (let* ((hash (string-take (basename source) 32))
                  (patchelf #$(file-append patchelf "/bin/patchelf"))
                  (pipe (open-pipe* OPEN_READ patchelf "--print-rpath"
                                    (string-append #$output "/lib/libecl.so")))
                  (line (read-line pipe))
                  (rpaths (delete-duplicates
                           (map (lambda (directory)
                                  (if (string-prefix? source directory)
                                      (string-append #$output "/lib")
                                      directory))
                                (string-split line #\:)))))
             (unless (zero? (close-pipe pipe))
               (error "patchelf could not read libecl's RUNPATH"))
             ;; Each contrib is a shared object: its original ECL RUNPATH
             ;; would retain the complete compiler.  Replace just that
             ;; directory, leaving the other library paths intact.  The
             ;; reference scan below pins this substitution: the source hash
             ;; is still present if an ELF field was not rewritten.
             (for-each
              (lambda (file)
                (invoke patchelf "--set-rpath" (string-join rpaths ":") file))
              (cons (string-append #$output "/lib/libecl.so")
                    (find-files #$output "\\.fas$")))
             (for-each
              (lambda (file)
                (invoke #$(file-append sed "/bin/sed") "-i" "-e"
                        (string-append "s|/" hash "-|/"
                                       (make-string 32 #\e) "-|g")
                        file))
              (find-files #$output (lambda (_ stat)
                                     (eq? 'regular (stat:type stat))))))
           (when (zero? (system* #$(file-append grep "/bin/grep") "-R" "-q"
                                 (string-append "/" (string-take (basename source)
                                                                32) "-")
                                 #$output))
             (error "the trimmed ECL still names its full install")))))))

;; goonix's Racket CS VM with position-independent code: crates/
;; veles-module-lang-racket is a shared object that links libracketcs.a, and
;; goonix compiles the VM without -fPIC ("relocation R_X86_64_32 against
;; `.rodata.str1.1' can not be used when making a shared object", in the
;; Chez Scheme kernel's schlib.o).  nixpkgs' compiler wrapper adds -fPIC to
;; every compilation.  Racket's configure hands its CFLAGS on to Chez
;; Scheme's.
(define racket-vm-cs/pic
  (package
    (inherit racket-vm-cs)
    (name "racket-vm-cs-pic")
    (arguments
     (substitute-keyword-arguments (package-arguments racket-vm-cs)
       ((#:configure-flags flags)
        #~(let ((flags #$flags))
            (unless (member #t (map (lambda (flag)
                                      (string-prefix? "CFLAGS=" flag))
                                    flags))
              (error "racket-vm-cs passes no CFLAGS to extend"))
            (map (lambda (flag)
                   (if (string-prefix? "CFLAGS=" flag)
                       (string-append flag " -fPIC")
                       flag))
                 flags)))))))

;; What crates/veles-lang-racket links and boots, in the layout its build.rs
;; and engine expect (the Nix flake's racketRuntime): lib/libracketcs.a,
;; lib/racket/{petite,scheme,racket}.boot, share/racket/collects and
;; etc/racket.  The Racket CS VM above has them in its own tree
;; (opt/racket-vm, with compiled files beside the collection sources); the
;; collects are linked, not copied.
(define veles-racket-runtime
  (computed-file
   (string-append "veles-racket-runtime-" (package-version racket-vm-cs/pic))
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils) (ice-9 match) (ice-9 regex))
         (define vm #$(file-append racket-vm-cs/pic "/opt/racket-vm"))
         (define (the-file name)
           ;; lib/NAME, where the origtree layout installs the libraries
           ;; and boot files, else the one file of that name in the VM.
           (let ((file (string-append vm "/lib/" name)))
             (if (file-exists? file)
                 file
                 (match (find-files vm (string-append "^" (regexp-quote name)
                                                      "$"))
                   ((file) file)
                   (files
                    (error "expected one file of this name in the Racket VM"
                           name files))))))
         (define collects (string-append vm "/collects"))
         (unless (file-exists? (string-append collects "/racket/base.rkt"))
           (error "the Racket VM has no collects/racket/base.rkt" vm))
         ;; Without compiled files Racket compiles racket/base at every
         ;; boot, which takes longer than the engine waits.
         (when (null? (find-files (string-append collects "/racket")
                                  "^base_rkt\\.zo$"))
           (error "the Racket VM has no compiled racket/base" vm))
         (mkdir-p (string-append #$output "/lib/racket"))
         (mkdir-p (string-append #$output "/share/racket"))
         (mkdir-p (string-append #$output "/etc/racket"))
         (copy-file (the-file "libracketcs.a")
                    (string-append #$output "/lib/libracketcs.a"))
         (for-each (lambda (boot)
                     (copy-file (the-file (string-append boot ".boot"))
                                (string-append #$output "/lib/racket/"
                                               boot ".boot")))
                   '("petite" "scheme" "racket"))
         (copy-recursively (string-append vm "/include")
                           (string-append #$output "/include/racket"))
         (symlink collects (string-append #$output "/share/racket/collects"))
         (call-with-output-file (string-append #$output
                                               "/etc/racket/config.rktd")
           (lambda (port)
             (format port "#hash((absolute-installation? . #t)
       (build-stamp . \"\")
       (lib-dir . ~s)
       (share-dir . ~s)
       (include-dir . ~s))~%"
                     (string-append #$output "/lib/racket")
                     (string-append #$output "/share/racket")
                     (string-append #$output "/include/racket"))))))))

;;;
;;; The image decoders the desktop shells out to (lib/media.tcl): dwebp,
;;; resvg and heif-dec.
;;;

;; libwebp without its OpenGL viewer, vwebp: freeglut brings Mesa and LLVM
;; into whatever runs dwebp (nixpkgs' libwebp has no viewer by default).
(define libwebp-sans-gl
  (package
    (inherit libwebp)
    (name "libwebp-sans-gl")
    (inputs (modify-inputs (package-inputs libwebp)
              (delete "freeglut")))))

;; libde265's dec265 viewer uses SDL, whose closure includes GTK and Mesa.
;; heif-dec needs only the codec library, so the viewer is not built.
(define libde265-sans-sdl
  (package
    (inherit libde265)
    (name "libde265-sans-sdl")
    (arguments
     (substitute-keyword-arguments (package-arguments libde265)
       ((#:phases phases)
        #~(modify-phases #$phases
            ;; Keep the package's real decoder regression, using the same
            ;; example decoder and fixture as the original check.  SDL is
            ;; an optional display backend of that program, not a codec
            ;; dependency; without its input CMake builds a console decoder.
            (replace 'check
              (lambda _
                (invoke "sh" "-c"
                        "test \"$(dec265/dec265 ../source/testdata/girlshy.h265 -q -o - | md5sum - | cut -d ' ' -f1)\" = b81538fa33a67278e5263e231e43ca98")))))))
    (inputs '())))

;; libheif without its gdk-pixbuf loader, which brings GTK and its world
;; into whatever runs heif-dec (the Nix flake takes libheif's bin output).
(define libheif-sans-pixbuf
  (package
    (inherit libheif)
    (name "libheif-sans-pixbuf")
    (arguments
     (substitute-keyword-arguments (package-arguments libheif)
       ((#:configure-flags flags #~'())
        #~(cons "-DWITH_GDK_PIXBUF=OFF" #$flags))
       ((#:phases phases)
        #~(modify-phases #$phases
            ;; The thumbnailer's entry, if it is still installed.
            (replace 'patch-dot-thumbnailer-files
              (lambda _
                (let ((file (string-append
                             #$output "/share/thumbnailers/heif.thumbnailer"))
                      (program (string-append #$output
                                              "/bin/heif-thumbnailer")))
                  (when (file-exists? file)
                    (substitute* file
                      (("TryExec=heif-thumbnailer")
                       (string-append "TryExec=" program))
                      (("Exec=heif-thumbnailer")
                       (string-append "Exec=" program)))))))))))
    (propagated-inputs
     (modify-inputs (package-propagated-inputs libheif)
       (replace "libde265" libde265-sans-sdl)))
    (inputs (modify-inputs (package-inputs libheif)
              (delete "gdk-pixbuf")))))

;;; Development tools.
;;;

;; The Nix shell's packages put rust-analyzer-nightly ahead of the stable
;; toolchain's analyzer.  Keep the same ordering here: this package is only
;; a link to the nightly analyzer, never a compiler or a library-path
;; wrapper.  goonix-toolchains patches the executable's interpreter and
;; RUNPATH, so its children must not inherit LD_LIBRARY_PATH.
(define rust-analyzer-nightly
  (let ((toolchain (rust-toolchain "nightly" #:profile 'minimal
                                   #:components '("rust-analyzer"))))
    (package
     (name "veles-rust-analyzer-nightly")
     (version (package-version toolchain))
     (source #f)
     (build-system trivial-build-system)
     (arguments
      (list
       #:modules '((guix build utils))
       #:builder
       #~(begin
           (use-modules (guix build utils))
           (let* ((bin (string-append #$output "/bin"))
                  (target (string-append bin "/rust-analyzer"))
                  (real (string-append #$toolchain "/bin/rust-analyzer")))
             (mkdir-p bin)
             (unless (file-exists? real)
               (error "the nightly toolchain has no rust-analyzer" real))
             (symlink real target)
             ;; This is a shell tool, not the compiler used by velesPkg.
             (invoke real "--version")))))
     (inputs (list toolchain))
     (home-page "https://rust-analyzer.github.io/")
     (synopsis "Nightly Rust analyzer for the veles-agent development shell")
     (description "A link to the nightly rust-analyzer executable from
 goonix-toolchains.  The stable Rust compiler remains unchanged.")
     (license (list license:asl2.0 license:expat)))))

;;;
;;; Programs of the tests.
;;;

;; typescript-language-server from its npm tarball, which has no
;; dependencies of its own (lib/cli.mjs is bundled).  Like nixpkgs, it falls
;; back to the TypeScript of this package's inputs when the project has none.
(define typescript-language-server
  (package
    (name "typescript-language-server")
    (version "5.3.0")
    (source
     (origin
       (method url-fetch)
       (uri (string-append "https://registry.npmjs.org/" name "/-/" name "-"
                           version ".tgz"))
       (sha256
        (base32 "03jnw4nawpyggpm3ysr4cdqd221033im0h3v5rjhh8gzgz0sr31r"))))
    (build-system gnu-build-system)
    (arguments
     (list
      #:tests? #f
      #:modules '((guix build gnu-build-system)
                  (guix build utils)
                  (ice-9 textual-ports))
      #:phases
      #~(modify-phases %standard-phases
          (delete 'configure)
          (delete 'build)
          (replace 'install
            (lambda* (#:key inputs #:allow-other-keys)
              (let* ((lib (string-append #$output "/lib/node_modules/"
                                         #$name))
                     (cli (string-append lib "/lib/cli.mjs"))
                     (program (string-append #$output "/bin/" #$name))
                     (tsserver (search-input-file
                                inputs
                                "lib/node_modules/typescript/lib/tsserver.js")))
                (copy-recursively "." lib)
                (substitute* cli
                  (("const fallbackVersionProvider = new TypeScriptVersionProvider\\(fallbackTsserverPath"
                    all)
                   (string-append "if (!fallbackTsserverPath) {\n"
                                  "      fallbackTsserverPath = '" tsserver
                                  "';\n    }\n    " all)))
                (unless (string-contains (call-with-input-file cli
                                           get-string-all)
                                         tsserver)
                  (error "cli.mjs has no fallback tsserver path to set"))
                (mkdir-p (dirname program))
                (call-with-output-file program
                  (lambda (port)
                    (format port "#!~a~%exec ~s ~s \"$@\"~%"
                            (search-input-file inputs "bin/bash")
                            (search-input-file inputs "bin/node")
                            cli)))
                (chmod program #o555)))))))
    (inputs (list node-lts node-typescript))
    (home-page "https://github.com/typescript-language-server/typescript-language-server")
    (synopsis "Language server for TypeScript and JavaScript")
    (description
     "typescript-language-server implements the Language Server Protocol on
top of TypeScript's tsserver.")
    (license (list license:asl2.0 license:expat))))

;; The client used by a gateway that drives a remote Podman service through
;; CONTAINER_HOST.  This is upstream's remote-only target, not goonix's local
;; runtime with conmon, networking helpers and their closure on PATH.
(define podman-remote
  (package
    (inherit podman)
    (name "podman-remote")
    (outputs '("out"))
    (arguments
     (list
      #:make-flags
      #~(list (string-append "CC=" #$(cc-for-target))
              (string-append "PREFIX=" #$output)
              "BUILDFLAGS=-trimpath")
      #:tests? #f
      #:phases
      #~(modify-phases %standard-phases
          (delete 'configure)
          (add-after 'unpack 'set-env
            (lambda _ (setenv "HOME" "/tmp")))
          (replace 'build
            (lambda* (#:key make-flags #:allow-other-keys)
              (apply invoke "make" "podman-remote" make-flags)))
          (replace 'install
            (lambda _
              (install-file "bin/podman-remote"
                            (string-append #$output "/bin"))
              (rename-file (string-append #$output "/bin/podman-remote")
                           (string-append #$output "/bin/podman")))))))
    (synopsis "Remote-only Podman client")
    (description "The Podman client for a remote service, built without the
local container runtime helpers.")))

(define* (podman-remote-check #:key (client podman-remote))
  (computed-file
   "podman-remote-check"
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils) (ice-9 popen)
                     (ice-9 textual-ports) (ice-9 binary-ports))
         (define program (string-append #$client "/bin/podman"))
         ;; Podman resolves its configuration and runtime directories even
         ;; for --version.  A builder's /homeless-shelter does not exist.
         (for-each
          (lambda (pair)
            (let ((directory (string-append (getcwd) "/" (cdr pair))))
              (mkdir directory)
              (chmod directory #o700)
              (setenv (car pair) directory)))
          `(("HOME" . "home")
            ("XDG_CONFIG_HOME" . "config")
            ("XDG_CACHE_HOME" . "cache")
            ("XDG_RUNTIME_DIR" . "runtime")
            ("TMPDIR" . "tmp")))
         (unless (and (file-exists? program)
                      (not (zero? (logand #o111 (stat:mode (stat program))))))
           (error "the remote Podman client is absent or not executable"))
         (let* ((pipe (open-pipe* OPEN_READ program "--version"))
                (answer (get-string-all pipe))
                (status (close-pipe pipe)))
           (unless (zero? (status:exit-val status))
             (error "podman --version failed" status))
           (unless (string-prefix? "podman version " answer)
             (error "unexpected remote client version" answer)))
         (let ((magic (call-with-input-file program
                        (lambda (port) (get-bytevector-n port 4)))))
           (unless (equal? magic #vu8(127 69 76 70))
             (error "the remote Podman client is not an ELF executable")))
         (for-each
          (lambda (path)
            (when (file-exists? (string-append #$client "/" path))
              (error "local container support leaked into the client" path)))
          '("bin/podman-remote" "bin/conmon" "bin/netavark" "bin/runc"
            "_guix" "libexec/podman"))
         (call-with-output-file #$output
           (lambda (port)
             (display "remote-only Podman client passed\n" port)))))))


;;;
;;; The crates of the tcltk workspace (the git dependency of Cargo.lock).
;;;

;; The tcltk workspace at the commit crates/veles-core/Cargo.toml pins (the
;; one of slopdrop's goonix flake).  A package build vendors its crates tcl
;; and tcl_derive by hand, because cargo cannot read a workspace as one
;; vendored crate.
(define tcltk-source
  (origin
    (method git-fetch)
    (uri (git-reference
          (url "https://github.com/oooutlk/tcltk")
          (commit "6a47ce0e120091f4dd72b89d38fd72808cdc81b3")))
    (file-name (git-file-name "rust-tcltk" "0.1.9.6a47ce0"))
    (sha256
     (base32 "1315dvw1w8f2n4r5ynlplmbvfag2jci2gyqa7nc26hsy1wf1yfbq"))))

;;;
;;; The development shell.
;;;

;; The Unifont version the committed veles-textart glyph table came
;; from (crates/veles-textart/font/VERSION).  scripts/textart-font.sh
;; defaults to that file for its version; this constant only names
;; the tarball the dev shell hands it.
(define %unifont-version "18.0.01")

(define* (veles-shell-variables #:key tcl-lsp
                               (fonts? #f)
                               (name (if fonts?
                                         "veles-agent-test-shell-variables"
                                         "veles-agent-shell-variables")))
  "Return a package that has links to the programs and installs the Nix
development shell names in its variables, and those variables as search
paths, relative to the profile, so that `guix shell' and `guix shell
--search-paths' both set them.  TCL-LSP is the package or flake output whose
bin/tcl-lsp the gateway runs (VELES_TCL_LSP)."
  (package
    (name name)
    (version "0")
    (source #f)
    (build-system trivial-build-system)
    (arguments
     (list
      #:modules '((guix build utils))
      #:builder
      #~(begin
          (use-modules (guix build utils))
          (let* ((share (string-append #$output "/share/veles-agent"))
                 (tools (string-append share "/test-lsp-bin")))
            (mkdir-p tools)
            (symlink #$veles-racket-runtime
                     (string-append share "/racket-home"))
            (symlink #$veles-ecl-runtime (string-append share "/ecl-home"))
            (symlink (string-append #$tcl-lsp "/bin/tcl-lsp")
                     (string-append share "/tcl-lsp"))
            (symlink (string-append #$unifont-source "/share/veles-agent/unifont-" #$%unifont-version ".tar.gz")
                     (string-append share "/unifont.tar.gz"))
            (symlink #$(file-append cosign "/bin/cosign")
                     (string-append share "/cosign"))
            ;; The fonts Tk measures text with, chosen as NixOS chooses
            ;; them for the Nix shell (its 52-nixos-default-fonts.conf),
            ;; and no others: the phone checks of instwindowtest fit with
            ;; Noto Sans and not with DejaVu Sans, which goonix's
            ;; fontconfig registers by default.  This is deliberately only
            ;; in the test shell: the normal development shell leaves the
            ;; user's desktop fonts alone.
            (when #$fonts?
              (call-with-output-file (string-append share "/fonts.conf")
                (lambda (port)
                  (format port "<?xml version=\"1.0\"?>
<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">
<fontconfig>
  <dir>~a/share/fonts</dir>
  <dir>~a/share/fonts</dir>
  <cachedir prefix=\"xdg\">fontconfig</cachedir>
  <alias binding=\"same\">
    <family>sans-serif</family>
    <prefer><family>Noto Sans</family></prefer>
  </alias>
  <alias binding=\"same\">
    <family>serif</family>
    <prefer><family>Noto Serif</family></prefer>
  </alias>
  <alias binding=\"same\">
    <family>monospace</family>
    <prefer><family>Hack</family><family>Noto Sans Mono</family></prefer>
  </alias>
  <include ignore_missing=\"yes\">~a/etc/fonts/conf.d</include>
</fontconfig>~%"
                          #$font-google-noto #$font-hack
                          #$fontconfig))))
            ;; The language servers and checkers of the real-server tests,
            ;; off PATH, as in the Nix shell.
            (for-each
             (lambda (program)
               (symlink program
                        (string-append tools "/" (basename program))))
             (list #$(file-append typescript-language-server
                                  "/bin/typescript-language-server")
                   #$(file-append node-typescript "/bin/tsc")
                   #$(file-append racket-minimal "/bin/racket")
                   #$(file-append ecl-26.5.5 "/bin/ecl")
                   #$(file-append clang "/bin/clang")
                   #$(file-append clang "/bin/clangd")))
            (for-each (lambda (file)
                        (unless (file-exists? file)
                          (error "missing" file)))
                      (find-files #$output (const #t)))))))
    (native-search-paths
     (append
      (list
      ;; bindgen (through the tcl crate's clib) loads libclang.
      (search-path-specification
       (variable "LIBCLANG_PATH")
       (separator #f)
       (files '("lib")))
      (search-path-specification
       (variable "TCL_LIBRARY")
       (separator #f)
       (files (list (tcl-library-directory tcl-8.6.16))))
      (search-path-specification
       (variable "TK_LIBRARY")
       (separator #f)
       (files (list (tk-library-directory tk-desktop))))
      ;; crates/veles-lang-racket: the install it links and boots, and the
      ;; directories of lz4, libiconv, zlib and ncurses beneath it.
      (search-path-specification
       (variable "VELES_RACKET_HOME")
       (separator #f)
       (files '("share/veles-agent/racket-home")))
      (search-path-specification
       (variable "VELES_RACKET_LIBS")
       (files '("lib")))
      ;; crates/veles-lang-lisp: the ECL it links and boots.
      (search-path-specification
       (variable "VELES_ECL_HOME")
       (separator #f)
       (files '("share/veles-agent/ecl-home")))
      ;; The shipped Tcl language server, where dev_check::find_program
      ;; looks before PATH.
      (search-path-specification
       (variable "VELES_TCL_LSP")
       (separator #f)
       (file-type 'regular)
       (files '("share/veles-agent/tcl-lsp")))
      (search-path-specification
       (variable "VELES_TEST_COSIGN")
       (separator #f)
       (file-type 'regular)
       (files '("share/veles-agent/cosign")))
      (search-path-specification
       (variable "UNIFONT_TARBALL")
       (file-type 'regular)
       (files '("share/veles-agent/unifont.tar.gz")))
      (search-path-specification
       (variable "VELES_TEST_LSP_PATH")
       (files '("share/veles-agent/test-lsp-bin"))))
      (if fonts?
          (list
           (search-path-specification
            (variable "FONTCONFIG_FILE")
            (separator #f)
            (file-type 'regular)
            (files '("share/veles-agent/fonts.conf"))))
          '())))
    (home-page "https://github.com/77787777778777/veles")
    (synopsis "Variables of the veles-agent development shell")
    (description "This package sets the variables of the veles-agent
development shell through its search paths.")
    (license license:agpl3)))


;; The environment of the Nix app `pool-three-rehearsal`
;; (scripts/g-three-nodes.sh), as search paths: VELES_BIN is the gateway
;; package's binary, TCLLIBPATH the tcllib directory, relative to the
;; profile so `guix shell --search-paths' sets them too.
(define veles-pool-env
  (package
    (name "veles-pool-env")
    (version "0")
    (source #f)
    (build-system trivial-build-system)
    (arguments
     (list
      #:modules '((guix build utils))
      #:builder
      #~(begin
          (use-modules (guix build utils))
          (mkdir-p #$output))))
    (native-search-paths
     (list
      (search-path-specification
       (variable "VELES_BIN")
       (file-type 'regular)
       (files '("bin/veles")))
      (search-path-specification
       (variable "TCLLIBPATH")
       (separator #f)
       (files '("lib")))))
    (home-page "https://github.com/77787777778777/veles")
    (synopsis "Environment of the three-node pool rehearsal")
    (description "Sets VELES_BIN and TCLLIBPATH for scripts/g-three-nodes.sh.")
    (license license:agpl3)))

;; cosign for the test that a rejected release cannot be installed
;; (crates/veles-cli/tests/install.rs) and on the gateway's PATH.
;; Upstream's release program, a static Go executable, through
;; goonix-toolchains' binary-package, as the toolchains take upstream's
;; binaries; the SHA-256 is the one of the release's cosign_checksums.txt.
(define %cosign-version "3.1.3")

(define cosign
  (binary-package
   #:name "cosign"
   #:version %cosign-version
   #:sources
   (lambda (system)
     (match system
       ("x86_64-linux"
        (list (origin
                (method url-fetch)
                (uri (string-append
                      "https://github.com/sigstore/cosign/releases/download/v"
                      %cosign-version "/cosign-linux-amd64"))
                (sha256
                 (base32
                  "0wbzzjgdznf71d94jl56f81lrngxx5d65qnpvpw5d031nxbwfaa6")))))
       (_ (error "cosign: no release executable recorded for" system))))
   #:install
   #~(lambda (roots outputs)
       (let ((program (string-append (assoc-ref outputs "out") "/bin/cosign")))
         (mkdir-p (dirname program))
         (copy-file (string-append (car roots) "/cosign-linux-amd64") program)
         (chmod program #o555)
         ;; A static executable runs here, where nothing else would.
         (invoke program "version")))
   #:supported-systems '("x86_64-linux")
   #:home-page "https://github.com/sigstore/cosign"
   #:synopsis "Sign and verify software artifacts"
   #:description
   "cosign signs and verifies container images and other artifacts with
Sigstore.  This package is upstream's release executable."
   #:license license:asl2.0))

;;;
;;; Unifont source for scripts/textart-font.sh.
;;;

;; The upstream Unifont source tarball at the version the committed
;; glyph table came from (crates/veles-textart/font/VERSION).
;; goonix's font-gnu-unifont (16.0.02) deletes font/precompiled in its
;; source snippet, so it cannot serve textart-font.sh, which reads the
;; .hex files from this tarball.  The output is the tarball itself,
;; under share/veles-agent/.
(define unifont-source
  (package
    (name "veles-unifont-source")
    (version %unifont-version)
    (source
     (origin
       (method url-fetch)
       (uri (list
             (string-append "https://unifoundry.com/pub/unifont/unifont-"
                            version "/unifont-" version ".tar.gz")
             (string-append "mirror://gnu/unifont/unifont-"
                            version "/unifont-" version ".tar.gz")))
       (sha256
        (base32 "1hqbn090m9azkcmlayqq6qkdwl5g3y1cgv2wfrl8fk63m93hidpa"))))
    (build-system trivial-build-system)
    (arguments
     (list
      #:modules '((guix build utils))
      #:builder
      #~(begin
          (use-modules (guix build utils))
          (mkdir-p (string-append #$output "/share/veles-agent"))
          (copy-file #$source
                     (string-append #$output "/share/veles-agent/unifont-"
                                    #$%unifont-version ".tar.gz")))))
    (home-page "https://unifoundry.com/unifont/index.html")
    (synopsis "GNU Unifont source tarball for textart-font.sh")
    (description "The upstream Unifont source, for rebuilding the
veles-textart glyph table from its precompiled .hex files.")
    (license license:gpl2+)))
