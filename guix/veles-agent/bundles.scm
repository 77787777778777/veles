;;; Portable Linux bundles for the workspace, with goonix pack -RR.
;;; The Nix bundle's absolute store names remain valid inside the private
;;; execution namespace; rewriting Racket's compiled paths is not a shortcut.
;;; podmanRemote is the remote-only client from the package module.

(define-module (veles-agent bundles)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module (guix store)
  #:use-module (guix monads)
  #:use-module (guix profiles)
  #:use-module (guix grafts)
  #:use-module ((guix modules) #:select (source-module-closure))
  #:use-module ((guix scripts pack)
                #:select (self-contained-tarball wrapped-manifest))
  #:use-module ((gnu compression) #:select (lookup-compressor))
  #:use-module ((gnu packages base) #:select (binutils tar))
  #:use-module ((gnu packages compression) #:select (zstd squashfs-tools))
  #:use-module ((gnu packages linux) #:select (util-linux))
  #:use-module ((gnu packages bash) #:select (bash static-bash))
  #:use-module ((gnu packages appimage) #:select (appimage-type2-runtime))
  #:use-module (rnrs bytevectors)
  #:use-module (ice-9 match)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-26)
  #:export (make-veles-bundles
            bundle-tree
            bundle-archive
            bundle-appimage
            bundle-check))

(define bundle-modules
  ;; NAME and the shared object's suffix in the SAME workspace package.
  '(("irc" . "irc")
    ("slopdrop" . "slopdrop")
    ("telegram" . "telegram")
    ("atproto-cmd" . "atproto_cmd")
    ("lang-js" . "lang_js")
    ("lang-racket" . "lang_racket")
    ("lang-lisp" . "lang_lisp")
    ("echo-module" . "echo")))

(define (bundle-architecture)
  (match (string-split (%current-system) #\-)
    ((arch . _)
     (unless (member arch '("x86_64" "aarch64"))
       (error "portable bundles support x86_64 and aarch64, not" arch))
     arch)
    (_ (error "cannot determine the bundle architecture" (%current-system)))))

(define (json-escape value)
  ;; The metadata writer accepts the strings in the fixed bundle schema.
  (apply string-append
         (map (lambda (character)
                (case character
                  ((#\") "\\\"")
                  ((#\\) "\\\\")
                  ((#\newline) "\\n")
                  ((#\return) "\\r")
                  ((#\tab) "\\t")
                  (else
                   (if (< (char->integer character) 32)
                       (error "unsupported control character in JSON")
                       (string character)))))
              (string->list value))))

(define (json-value value)
  (cond
   ((string? value) (string-append "\"" (json-escape value) "\""))
   ((and (pair? value) (pair? (car value)) (symbol? (caar value)))
    (string-append
     "{" (string-join (map (lambda (pair)
                             (string-append (json-value (symbol->string
                                                         (car pair)))
                                            ":" (json-value (cdr pair))))
                           value) ",")
     "}"))
   ((list? value)
    (string-append "[" (string-join (map json-value value) ",") "]"))
   (else (error "unsupported bundle metadata value" value))))

(define (bundle-info version revision)
  (plain-file
   "veles-bundle-info.json"
   (string-append
    (json-value
     `((name . "veles")
       (version . ,version)
       (revision . ,revision)
       (architecture . ,(bundle-architecture))
       (runtime . "self-contained closure with a static user-namespace launcher")
       (modules . ,(map car bundle-modules))
       (processPlugins . ("atproto" "echo"))
       (tclPlugins . ("tcl-anthropic-driver"))
       (languageServers . ("tcl-lsp"))
       (sourcePackage . "veles-agent")))
    "\n")))

(define (bundle-payload name veles racket-runtime ecl-runtime
                        echo-plugin atproto-plugin tcl-lsp podman-remote
                        license third-party-licenses icon info)
  ;; A single modified copy of the workspace enters the pack profile.  The
  ;; profile, rather than a nested pre-copied store, supplies its closure.
  (computed-file
   name
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils) (ice-9 binary-ports)
                      (ice-9 textual-ports) (rnrs bytevectors) (srfi srfi-1))
         (define (fail message . details)
           (apply error (string-append "veles bundle: " message) details))
         (define (package-file name) (string-append #$output "/" name))
         (define (write-bundle-launcher port bash podman-remote veles)
           (format port "#!~a/bin/bash
set -eu
if [ -n \"${VELES_BUNDLE_ROOT:-}\" ]; then
    root=$VELES_BUNDLE_ROOT
elif [ -n \"${APPDIR:-}\" ]; then
    root=$APPDIR
else
    echo 'veles bundle: the launcher has no bundle root' >&2
    exit 1
fi
VELES_BUNDLE_ROOT=$root
export VELES_BUNDLE_ROOT
# Host libraries and module paths must not override the packed runtime.
unset LD_LIBRARY_PATH NIX_STORE PYTHONPATH
unset GUILE_LOAD_PATH GUILE_LOAD_COMPILED_PATH
if [ -z \"${VELES_PODMAN_BIN:-}\" ] && ! command -v podman >/dev/null 2>&1; then
    VELES_PODMAN_BIN=~a/bin/podman
    export VELES_PODMAN_BIN
fi
# The engine's clap command name is fixed to veles; it has no multicall
# dispatch through argv[0]. Forward only the user's arguments.
exec -a veles ~a/bin/veles \"$@\"\n" bash podman-remote veles))
         (define (writable-copy root)
          (for-each
           (lambda (file)
             (let ((info (lstat file)))
               (case (stat:type info)
                 ((directory) (chmod file #o755))
                 ((regular) (chmod file (logior #o600 (stat:mode info)))))))
           (find-files root #:directories? #t)))
        (copy-recursively #$veles #$output #:keep-permissions? #t)
        ;; Store inputs are read-only; this private payload is rewritten
        ;; before it enters the pack profile.
        (writable-copy #$output)
         (for-each
          (lambda (file)
            (when (file-exists? (package-file file))
              (delete-file (package-file file))))
          '("bin/ulsh" "bin/veles-userland-broker" "bin/veles-gw"
            "bin/veles-plugin-echo" "bin/veles-plugin-atproto"))
         (unless (file-exists? (package-file "bin/veles"))
           (fail "the workspace has no veles executable"))
         (for-each
          (lambda (pair)
            (let* ((module (car pair))
                   (suffix (cdr pair))
                   (directory (package-file
                               (string-append "lib/veles/modules/" module)))
                   (library (package-file
                             (string-append "lib/libveles_module_" suffix
                                            ".so"))))
              (unless (file-exists? library) (fail "missing module" library))
              (mkdir-p directory)
              (symlink (string-append "../../../libveles_module_" suffix ".so")
                       (string-append directory "/module.so"))
              (call-with-output-file (string-append directory "/plugin.toml")
                (lambda (port)
                  (format port "name = ~s~%kind = \"module\"~%~
entry = \"module.so\"~%description = ~s~%"
                          module (string-append "In-process module " module))))))
          '#$bundle-modules)
         (for-each
          (lambda (plugin binary)
            (let ((source (string-append plugin "/lib/veles/plugins/"
                                         binary "/veles-plugin-" binary))
                  (destination (package-file
                                (string-append "lib/veles/plugins/" binary))))
              (unless (file-exists? source)
                (fail "missing static process plugin" source))
              (mkdir-p (dirname destination))
              (copy-recursively (dirname source) destination)
              (writable-copy destination)
              (symlink (string-append "../lib/veles/plugins/" binary
                                      "/veles-plugin-" binary)
                       (package-file (string-append "bin/veles-plugin-"
                                                    binary)))))
          (list #$echo-plugin #$atproto-plugin) '("echo" "atproto"))
         (for-each
          (lambda (file)
            (unless (file-exists? (package-file file))
              (fail "missing payload file" file)))
          '("share/veles/plugins/tcl-anthropic-driver/plugin.toml"
            "share/veles/browser-extension/manifest.json"))
         ;; Strip the workspace's release objects, not the third-party
         ;; closure.  Check the ABI marker's bytes after stripping, rather
         ;; than objcopy's exit status (which can be zero for an empty result).
         (for-each
          (lambda (file)
            (when (and (eq? 'regular (stat:type (lstat file)))
                       (not (zero? (logand #o111 (stat:mode (stat file)))))
                       (elf-file? file))
              (invoke #$(file-append binutils "/bin/strip")
                      "--strip-unneeded" file)))
          (find-files #$output))
         (for-each
          (lambda (pair)
            (let ((library (package-file
                            (string-append "lib/libveles_module_" (cdr pair)
                                           ".so"))))
              (invoke #$(file-append binutils "/bin/objcopy")
                      "-O" "binary" "--only-section=.veles_module_key"
                      library "module-key.bin")
              (let ((key (call-with-input-file "module-key.bin"
                           get-bytevector-all)))
                (unless (and (= 64 (bytevector-length key))
                             (every (lambda (byte)
                                      (or (and (>= byte 48) (<= byte 57))
                                          (and (>= byte 97) (<= byte 102))))
                                    (bytevector->u8-list key)))
                  (fail "the module ABI key is not 64 lowercase hex digits"
                        library (bytevector-length key)
                       (bytevector->u8-list key))))))
          '#$bundle-modules)
         ;; The engine and its wrapper stay at their installed names; only
         ;; the wrapper is replaced by this relocatable launcher.
         (call-with-output-file (package-file "bin/veles")
           (lambda (port)
             (write-bundle-launcher port #$bash #$podman-remote #$veles)))
         (chmod (package-file "bin/veles") #o755)
         (for-each
          (lambda (file)
            (when (or (string=? "cargo" (basename file))
                      (string=? "rustc" (basename file))
                      (string-suffix? "/lib/rustlib/src" file))
              (fail "the development toolchain leaked into the bundle" file)))
          (find-files #$output))
         ;; Reference the complete runtime closure in this payload, rather
         ;; than putting its programs in bin/ and wrapping each one.
         (copy-file (string-append #$podman-remote "/bin/podman")
                    (package-file "podman-client-reference"))
         (let ((language-server (string-append #$tcl-lsp "/bin/tcl-lsp")))
           (unless (file-exists? language-server)
             (fail "the Tcl language server is absent"))
           (unless (string-contains
                    (call-with-input-file
                        (string-append #$veles "/bin/veles") get-string-all)
                    language-server)
             (fail "the workspace does not name its Tcl language server"))
           (symlink language-server (package-file "tcl-lsp-reference")))
         (symlink #$racket-runtime (package-file "racket-runtime-reference"))
         (symlink #$ecl-runtime (package-file "ecl-runtime-reference"))
         (symlink #$echo-plugin (package-file "echo-plugin-reference"))
         (symlink #$atproto-plugin (package-file "atproto-plugin-reference"))
         (copy-file #$info (package-file "BUNDLE-INFO.json"))
         (copy-file #$license (package-file "LICENSE"))
         (copy-file #$third-party-licenses
                    (package-file "THIRD_PARTY_LICENSES.md"))
         (copy-file #$icon (package-file "veles.svg"))
         (symlink "veles.svg" (package-file ".DirIcon"))
         (call-with-output-file (package-file "veles.desktop")
           (lambda (port)
             (display "[Desktop Entry]\nType=Application\nName=Veles\n\
Comment=Rust core and Tcl scripting personal agent\n\
Exec=veles gui\nIcon=veles\nTerminal=false\nCategories=Utility;\n" port)))))))

(define (bundle-outer-launcher)
  ;; This ordinary /bin/sh program is the public entry point.  It does not
  ;; move the -RR wrapper: that wrapper runs at its profile-shaped store path
  ;; and therefore derives the copied store correctly from /proc/self/exe.
  (computed-file
   "veles-bundle-outer"
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils))
         (mkdir-p (string-append #$output "/bin"))
         (call-with-output-file (string-append #$output "/bin/veles-launch")
           (lambda (port)
             (display "#!/bin/sh
set -eu
if [ -n \"${VELES_BUNDLE_ROOT:-}\" ]; then
    root=$VELES_BUNDLE_ROOT
elif [ -n \"${APPDIR:-}\" ]; then
    root=$APPDIR
else
    here=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd -P)
    root=$(CDPATH= cd -- \"$here/..\" && pwd -P)
fi
VELES_BUNDLE_ROOT=$root
export VELES_BUNDLE_ROOT
count=0
wrapped=
for candidate in \"$root\"/gnu/store/*-wrapperR/bin/veles; do
    if [ -x \"$candidate\" ]; then
        count=$((count + 1))
        wrapped=$candidate
    fi
done
if [ \"$count\" -ne 1 ]; then
    echo \"veles bundle: expected one pack -RR launcher, found $count\" >&2
    exit 1
fi
exec \"$wrapped\" \"$@\"
" port)))
         (chmod (string-append #$output "/bin/veles-launch") #o755)
         ;; AppRun uses bin/veles; the archive keeps veles-launch too.
         (copy-file (string-append #$output "/bin/veles-launch")
                    (string-append #$output "/bin/veles"))
         (chmod (string-append #$output "/bin/veles") #o755)))))

(define (pack-profile payload outer)
  (profile
   (name "veles-bundle-profile")
   (content
    (concatenate-manifests
     (list
      (wrapped-manifest
       (manifest
        (list (manifest-entry
               (name "veles-bundle")
               (version "portable")
               (item payload))))
       #:proot? #t)
      (manifest
       (list (manifest-entry
              (name "veles-bundle-outer")
              (version "portable")
              (item outer)))))))
   (hooks '())
   (locales? #f)
   (relative-symlinks? #t)))

(define (bundle-tree-output name profile payload info)
  ;; The tree has the same complete closure as the archive and AppImage.
  ;; Its public launcher is the outer shell script, not a copied -RR binary.
  (let ((modules
         (source-module-closure
          '((guix build store-copy))
          #:select?
          (lambda (module)
            (match module
              (((or 'guix 'gnu) _ ...)
               (not (equal? module '(guix store deduplication))))
              (_ #f))))))
    (computed-file
     name
     (with-imported-modules modules
       #~(begin
           (use-modules (guix build utils) (guix build store-copy))
           (mkdir #$output)
           (populate-store '("profile") #$output #:deduplicate? #f)
           (mkdir-p (string-append #$output "/bin"))
           (copy-file (string-append #$profile "/bin/veles-launch")
                      (string-append #$output "/bin/veles"))
           (chmod (string-append #$output "/bin/veles") #o755)
           (symlink "bin/veles" (string-append #$output "/AppRun"))
           (copy-file #$info (string-append #$output "/BUNDLE-INFO.json"))
           (for-each
            (lambda (file)
              (copy-file (string-append #$payload "/" file)
                         (string-append #$output "/" file)))
            '("LICENSE" "THIRD_PARTY_LICENSES.md" "veles.svg"
              "veles.desktop"))
           (symlink "veles.svg" (string-append #$output "/.DirIcon"))))
     #:options `(#:references-graphs (("profile" ,profile))))))

(define (lower-pack-value value)
  ;; Pack's format builders return a store-monadic derivation, unlike the
  ;; file-like values of computed-file.  Lower it at this boundary.
  (with-store store
    (run-with-store store value)))

(define (pack-archive name profile info)
  (let ((archive
         (parameterize ((%graft? #f))
           (lower-pack-value
            (self-contained-tarball
           name profile
           #:profile-name ""
           #:compressor (lookup-compressor "zstd")
           #:deduplicate? #f
           #:symlinks '(("/bin/veles" -> "bin/veles-launch")
                        ("/AppRun" -> "bin/veles-launch")
                        ("/BUNDLE-INFO.json" -> "BUNDLE-INFO.json")
                        ("/LICENSE" -> "LICENSE")
                        ("/THIRD_PARTY_LICENSES.md" -> "THIRD_PARTY_LICENSES.md")
                        ("/veles.svg" -> "veles.svg")
                        ("/.DirIcon" -> "veles.svg")
                        ("/veles.desktop" -> "veles.desktop"))))))
        (file-name (string-append name ".tar.zst")))
    (computed-file
     (string-append name "-archive")
     (with-imported-modules '((guix build utils))
       #~(begin
           (use-modules (guix build utils))
           (mkdir #$output)
           (copy-file #$archive (string-append #$output "/" #$file-name))
           (copy-file #$info (string-append #$output "/" #$name ".json")))))))

(define (pack-appimage name profile info)
  ;; Goonix's AppImage builder supplies the -RR closure and type-2 runtime.
  ;; This small variant also populates the root files that its tarball
  ;; builder supports: the portable contract is the same in every format.
  (let* ((modules
          (source-module-closure
           '((guix build store-copy) (guix build utils))
           #:select?
           (lambda (module)
             (and (match module
                    (((or 'guix 'gnu) _ ...) #t)
                    (_ #f))
                  (not (equal? module '(guix store deduplication)))))))
         (appimage-builder
          (with-imported-modules modules
            #~(begin
                (use-modules (guix build store-copy) (guix build utils)
                             (srfi srfi-1))
                (define appdir "AppDir")
                (mkdir appdir)
                (populate-store '("profile") appdir #:deduplicate? #f)
                (let* ((items (map store-info-item
                                   (call-with-input-file "profile"
                                     read-reference-graph)))
                       (packed-profile
                        (find (lambda (item)
                                (string-suffix? "-profile" item)) items)))
                  (unless packed-profile
                    (error "the AppImage profile is absent"))
                  (define (link target link)
                    (let ((target (string-append "." packed-profile "/"
                                                 target)))
                      (mkdir-p (dirname (string-append appdir "/" link)))
                      (symlink target (string-append appdir "/" link))))
                  (link "bin/veles-launch" "AppRun")
                  (link "bin/veles-launch" "bin/veles")
                  (for-each
                   (lambda (file) (link file file))
                   '("BUNDLE-INFO.json" "LICENSE" "THIRD_PARTY_LICENSES.md"
                     "veles.svg" "veles.desktop"))
                  (link "veles.svg" ".DirIcon"))
                (invoke #$(file-append squashfs-tools "/bin/mksquashfs")
                        appdir "squashfs" "-root-owned" "-noappend"
                        "-comp" "zstd")
                (call-with-output-file #$output
                  (lambda (output)
                    (for-each
                     (lambda (input)
                       (call-with-input-file input
                         (lambda (port) (dump-port port output))))
                     (list #$(file-append appimage-type2-runtime "/bin/runtime")
                           "squashfs"))))
                (chmod #$output #o555))))
         (image (parameterize ((%graft? #f))
                  (lower-pack-value
                   (gexp->derivation
                  (string-append name ".AppImage") appimage-builder
                  #:references-graphs `(("profile" ,profile)))))))
    (computed-file
     (string-append name "-appimage")
     (with-imported-modules '((guix build utils))
       #~(begin
           (use-modules (guix build utils))
           (mkdir #$output)
           (copy-file #$image (string-append #$output "/" #$name ".AppImage"))
           (chmod (string-append #$output "/" #$name ".AppImage") #o755)
           (copy-file #$info (string-append #$output "/" #$name ".json")))))))

(define* (make-veles-bundles
         #:key veles racket-runtime ecl-runtime echo-plugin atproto-plugin
         tcl-lsp podman-remote revision license third-party-licenses icon)
  "Return the tree, tar.zst and AppImage outputs of the portable workspace."
  (let* ((version (package-version veles))
         (arch (bundle-architecture))
         (short-revision (if (> (string-length revision) 7)
                             (string-take revision 7)
                             revision))
         (name (string-append "veles-" version "-" short-revision
                              "-linux-" arch))
         (info (bundle-info version revision))
         (payload (bundle-payload
                   name veles racket-runtime ecl-runtime echo-plugin
                   atproto-plugin tcl-lsp podman-remote license
                   third-party-licenses icon info))
         (profile (pack-profile payload (bundle-outer-launcher))))
    (list (cons 'tree (bundle-tree-output name profile payload info))
          (cons 'archive (pack-archive name profile info))
          (cons 'appimage (pack-appimage name profile info))
          (cons 'name name)
          (cons 'info info)
          (cons 'version version)
          (cons 'runtimes (list racket-runtime ecl-runtime echo-plugin
                                atproto-plugin tcl-lsp podman-remote)))))

(define (bundle-part bundles key)
  (or (assq-ref bundles key)
      (error "the bundle definition lacks" key)))
(define bundle-tree (cut bundle-part <> 'tree))
(define bundle-archive (cut bundle-part <> 'archive))
(define bundle-appimage (cut bundle-part <> 'appimage))

(define* (bundle-check bundles kind #:key (mutate-version? #f)
                       (mutate-entry-point? #f))
  "Run the selected bundle's entry point with the host store hidden.
The mutation options intentionally make this check fail."
  (let* ((key (match kind
                ((or 'tree 'archive 'appimage) kind)
                (_ (error "unknown bundle kind" kind))))
         (bundle (bundle-part bundles key))
         (name (string-append "veles-bundle-" (symbol->string kind)
                              (cond (mutate-version? "-version-mutation")
                                    (mutate-entry-point? "-entry-mutation")
                                    (else "")) "-check"))
         (expected-version
          (string-append "veles-agent " (bundle-part bundles 'version) "\n"))
         (runtimes (or (assq-ref bundles 'runtimes)
                       (error "the bundle definition lacks its runtime roots")))
         (payload-name (or (assq-ref bundles 'name)
                           (error "the bundle definition lacks its name"))))
    (computed-file
     name
     (with-imported-modules '((guix build utils))
       #~(begin
           (use-modules (guix build utils) (ice-9 popen)
                        (ice-9 binary-ports) (ice-9 textual-ports)
                        (ice-9 match) (ice-9 regex) (ice-9 rdelim)
                        (ice-9 receive) (srfi srfi-1))
           (define (fail message . details)
             (apply error (string-append "bundle check: " message) details))
           (define directory (string-append (getcwd) "/empty-unpack"))
           (mkdir directory)
           (define (assert-extracted-store root)
             (unless (file-exists? (string-append root "/gnu/store"))
               (fail "extraction produced no gnu/store" root)))
           (define entry-name
             (if #$(eq? kind 'appimage) "AppRun" "bin/veles"))
           (define artifact #$bundle)
           (define root
             (cond
              (#$(eq? kind 'tree)
               (copy-recursively artifact (string-append directory "/bundle")
                                 #:keep-mtime? #t
                                 #:keep-permissions? #t)
               (string-append directory "/bundle"))
              (#$(eq? kind 'archive)
               (let ((archives (find-files artifact "\\.tar\\.zst$")))
                 (unless (= 1 (length archives))
                   (fail "expected one archive" archives))
                 (invoke #$(file-append zstd "/bin/zstd")
                         "-d" "-q" "-c" (car archives)
                         "-o" (string-append directory "/bundle.tar"))
                 (invoke #$(file-append tar "/bin/tar") "-xf"
                         (string-append directory "/bundle.tar")
                         "-C" directory)
                 directory))
              (else
               (let ((images (find-files artifact "\\.AppImage$")))
                 (unless (= 1 (length images))
                   (fail "expected one AppImage" images))
                 ;; with-directory-excursion takes body forms, not a thunk.
                 ;; Execute the extraction before looking for its root.
                 (with-directory-excursion directory
                   (invoke (car images) "--appimage-extract"))
                 (let ((root (string-append directory "/squashfs-root")))
                   (assert-extracted-store root)
                   root)))))
           (assert-extracted-store root)
           (when (string-contains #$payload-name "-dirty-")
             (fail "the bundle was built from a dirty tree" #$payload-name))
           (let ((launchers
                  (find-files (string-append root "/gnu/store")
                              "^veles$" #:directories? #f)))
             (unless (any
                      (lambda (file)
                        (string=?
                         (call-with-input-file file read-line)
                         (string-append "#!"
                                        #$(file-append bash "/bin/bash"))))
                      launchers)
               (fail "the workspace launcher is not interpreted by packed Bash"
                     launchers)))
           (let ((packages (find-files (string-append root "/gnu/store")
                                       (string-append "-" (regexp-quote #$payload-name)
                                                      "$")
                                       #:directories? #t)))
             (unless (= 1 (length packages))
               (fail "the bundle has no unique workspace payload" packages)))
           (when #$mutate-entry-point?
             (let ((entry (string-append root "/" entry-name)))
               ;; A copied tree retains the store's read-only directories.
               ;; Permit this mutation to reach the missing-entry assertion.
               (chmod (dirname entry) #o755)
               (delete-file entry)))
           (let ((entry (string-append root "/" entry-name)))
             (setenv "BUNDLE_ENTRY" entry)
             (unless (and (file-exists? entry)
                          (not (zero? (logand #o111 (stat:mode (stat entry))))))
               (fail "bundle entry point is absent or not executable" entry))
             (unless (string=? "#!/bin/sh"
                               (call-with-input-file entry read-line))
               (fail "the public launcher must keep its /bin/sh shebang" entry))
             (let ((wrappers
                    (find-files (string-append root "/gnu/store")
                                "-wrapperR$" #:directories? #t)))
               (unless (= 1 (length wrappers))
                 (fail "expected one pack -RR wrapper" wrappers))
               (let* ((program (string-append (car wrappers) "/bin/veles"))
                      (magic (call-with-input-file program
                               (lambda (port) (get-bytevector-n port 4)))))
                 (unless (equal? magic #vu8(127 69 76 70))
                   (fail "the pack -RR launcher is not an ELF wrapper"))))
             (setenv "BUNDLE_ROOT" root)
             (setenv "BUNDLE_ENTRY" entry)
             (setenv "BUNDLE_STDERR" (string-append directory "/bundle-stderr"))
             (setenv "ORIGINAL_STORE_PROGRAM"
                     #$(file-append util-linux "/bin/unshare"))
             (setenv "MOUNT_PROGRAM" #$(file-append util-linux "/bin/mount"))
             ;; The sandbox has no /bin/sh. This copied static interpreter
             ;; tests the unchanged public launcher without its store path.
             (let ((static-shell (string-append directory "/static-sh")))
               (copy-file #$(file-append static-bash "/bin/bash")
                          static-shell)
               (chmod static-shell #o555)
               (setenv "STATIC_SH" static-shell))
             (setenv "VELES_BUNDLE_ROOT" root)
             (setenv "HOME" directory)
             (setenv "TMPDIR" directory))
           (define* (run-without-store arguments #:key (expect-status 0)
                                        root entry
                                        (label "mtime-preserving"))
             (let* ((stdout-file
                    (string-append directory "/bundle-stdout-" label))
                   (stderr-file
                    (string-append directory "/bundle-stderr-" label))
                   (shell-script
                    "set -e
\"$MOUNT_PROGRAM\" -t tmpfs -o ro none /gnu/store
if test -e \"$ORIGINAL_STORE_PROGRAM\"; then
    echo 'original store program is still visible' >&2
    exit 1
fi
case \"$STATIC_SH\" in
    /gnu/store/*)
        echo 'static shell is still under the hidden store' >&2
        exit 1 ;;
esac
export VELES_BUNDLE_ROOT
\"$STATIC_SH\" \"$BUNDLE_ENTRY\" \"$@\"")
                   (argv
                    (append
                     (list #$(file-append util-linux "/bin/unshare")
                           "-mrf" #$(file-append bash "/bin/sh") "-c"
                           shell-script "bundle-check")
                     arguments)))
               (setenv "VELES_BUNDLE_ROOT" root)
               (setenv "BUNDLE_ROOT" root)
               (setenv "BUNDLE_ENTRY" entry)
               (setenv "BUNDLE_STDOUT" stdout-file)
               (setenv "BUNDLE_STDERR" stderr-file)
               (setenv "HOME" (string-append directory "/home-" label))
               (setenv "TMPDIR" directory)
               (let ((status
                      (with-output-to-file stdout-file
                        (lambda ()
                          (with-error-to-file stderr-file
                            (lambda ()
                              (apply system* (car argv) (cdr argv)))))))
                    (answer (call-with-input-file stdout-file get-string-all))
                    (error-text (call-with-input-file stderr-file get-string-all)))
                 (unless (or (not status) (= expect-status status))
                   (fail "command failed with captured stdout and stderr"
                         argv
                         'wait-status status 'exit (status:exit-val status)
                         'signal (status:term-sig status)
                         'stdout answer 'stderr error-text))
                 (values answer error-text))))
           (define (check-entrypoint root entry label)
             (receive (answer error-text)
                 (run-without-store '("version") #:root root #:entry entry
                                    #:label label)
               (unless (string=? error-text "")
                 (fail "version wrote unexpected diagnostics" error-text))
               (let ((expected (if #$mutate-version?
                                   "veles-agent mutation-not-the-version\n"
                                   #$expected-version)))
                 (unless (string=? answer expected)
                   (fail "entry point returned a different version"
                         answer expected))))
             (receive (forwarding error-text)
                 ;; clap reports command-line usage errors with exit 2;
                 ;; Guile's raw wait status encodes that as 512.
                 (run-without-store '("version" "--bundle-forward-probe")
                                    #:expect-status 512 #:root root
                                    #:entry entry #:label label)
               (unless (string=? forwarding "")
                 (fail "argument-error probe wrote to stdout" forwarding))
               (let ((expected
                      (string-append
                       "error: unexpected argument '--bundle-forward-probe' found\n"
                       "\nUsage: veles version [OPTIONS]\n"
                       "\nFor more information, try '--help'.\n")))
                 (unless (string=? error-text expected)
                   (fail "arguments were not forwarded once and in order"
                         error-text expected)))))
           (check-entrypoint root (string-append root "/" entry-name)
                             "preserved")
           (unless #$mutate-entry-point?
             ;; GNU cp -r and an unpacker may replace the source mtimes. Do
             ;; not rely on which file happened to be copied last: give all
             ;; regular files a new timestamp, including Scheme and its .go.
             (let ((plain-root (string-append directory "/plain-copy"))
                   (now (current-time)))
               (copy-recursively root plain-root
                                 #:keep-mtime? #t #:keep-permissions? #t)
               (for-each (lambda (file)
                           (let ((info (lstat file)))
                             (when (eq? 'regular (stat:type info))
                               (utime file now now 0 0))))
                         (find-files plain-root))
               (check-entrypoint plain-root
                                 (string-append plain-root "/" entry-name)
                                 "plain")))
           (for-each
            (lambda (file)
              (unless (file-exists? (string-append root "/" file))
                (fail "missing distribution file" file)))
            '("BUNDLE-INFO.json" "LICENSE" "THIRD_PARTY_LICENSES.md"
              "veles.svg" "veles.desktop"))
           (for-each
            (lambda (runtime)
              (unless (file-exists? (string-append root runtime))
                (fail "a named runtime is absent from the bundle" runtime)))
            '#$runtimes)
           (for-each
            (lambda (file)
              (when (or (string=? "cargo" (basename file))
                        (string=? "rustc" (basename file))
                        (string-suffix? "/lib/rustlib/src" file))
                (fail "the development toolchain leaked into the bundle" file)))
            (find-files root))
           (call-with-output-file #$output
             (lambda (port)
               (format port "bundle ~a entry point and version passed\n"
                       #$(symbol->string kind)))))))))
