;;; Docker/OCI-compatible archives for the gateway and ticket signer.
;;; Pack owns the profile closure and layer.  Its Docker config cannot carry
;;; the deployment's user, working directory, command, labels or ports, so a
;;; separate deterministic step adds those fields without changing the layer.

(define-module (veles-agent oci)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module (guix profiles)
  #:use-module ((guix modules) #:select (source-module-closure))
  #:use-module (guix store)
  #:use-module (guix monads)
  #:use-module (guix derivations)
  #:use-module (guix grafts)
  #:use-module ((guix scripts pack) #:select (docker-image))
  #:use-module ((gnu compression) #:select (lookup-compressor))
  #:use-module ((gnu packages base) #:select (tar))
  #:use-module ((gnu packages bash) #:select (bash-minimal))
  #:use-module ((gnu packages compression) #:select (gzip))
  #:use-module ((gnu packages nss) #:select (nss-certs))
  #:use-module ((gnu packages curl) #:select (curl))
  #:use-module ((gnu packages less) #:select (less))
  #:use-module ((gnu packages linux) #:select (iproute))
  #:use-module ((gnu packages busybox) #:select (busybox))
  #:use-module ((gnu packages guile) #:select (guile-json-3))
  #:use-module ((veles-agent packages) #:select (tcl-8.6.16 podman-remote))
  #:use-module (veles-agent oci-config)
  #:use-module (srfi srfi-1)
  #:export (make-veles-oci-images
            veles-oci-check))

(define (image-nss home)
  "Return the NSS records that Nix's fakeNss puts in both images."
  (computed-file
   "veles-image-nss"
   #~(begin
       (mkdir #$output)
       (mkdir (string-append #$output "/etc"))
       (for-each
        (lambda (name text)
          (call-with-output-file (string-append #$output "/etc/" name)
            (lambda (port) (display text port))))
        '("passwd" "group" "nsswitch.conf")
        (list (string-append
               "root:x:0:0:root user:/var/empty:/bin/sh\n"
               "veles:x:1000:1000:veles:" #$home ":/bin/sh\n"
               "nobody:x:65534:65534:nobody:/var/empty:/bin/sh\n")
              "root:x:0:\nveles:x:1000:\nnobody:x:65534:\n"
              "hosts: files dns\n")))))

(define (image-shell)
  "Provide /bin/sh in the profile for the image's shell entrypoint."
  (computed-file
   "veles-image-shell"
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils))
         (mkdir-p (string-append #$output "/bin"))
         (symlink #$(file-append bash-minimal "/bin/bash")
                  (string-append #$output "/bin/sh"))))))

(define (image-ca-alias manifest)
  "Provide both certificate filenames, backed by the generated CA bundle."
  (let ((bundle
         (with-store store
           (run-with-store store
             (mlet* %store-monad
                 ((drv (ca-certificate-bundle manifest)))
               (return drv))))))
    (computed-file
     "veles-image-ca-alias"
     (with-imported-modules '((guix build utils))
       #~(begin
           (use-modules (guix build utils))
           (let ((directory (string-append #$output "/etc/ssl/certs")))
             (mkdir-p directory)
             (symlink #$(file-append bundle
                                    "/etc/ssl/certs/ca-certificates.crt")
                      (string-append directory "/ca-bundle.crt"))))))))

(define (oci-profile image packages home)
  (profile
   (name "veles-oci-profile")
   (content
    (concatenate-manifests
     (list (packages->manifest
            (delete-duplicates (append (list image) packages (list nss-certs))))
           (manifest
            (list
             (manifest-entry
              (name "veles-image-nss")
              (version "0")
              (item (image-nss home)))
             (manifest-entry
              (name "veles-image-shell")
              (version "0")
              (item (image-shell)))
             (manifest-entry
              (name "veles-image-ca-alias")
              (version "0")
              (item (image-ca-alias (packages->manifest
                                     (list nss-certs))))))))))
   ;; Keep the certificate bundle hook: the package has individual
   ;; certificates, whereas the Nix certificate environment names a bundle.
   (locales? #f)))

(define* (oci-metadata image packages environment command labels port home
                       #:key repository tag)
  "Return the final archive, changing only pack's Docker metadata.
ENVIRONMENT is an alist of literal strings.  The profile's certificate
paths are appended by the builder, after the profile has been lowered."
  (let* ((profile (oci-profile image packages home))
         (base
          (parameterize ((%graft? #f))
            (with-store store
              (run-with-store
               store
               (docker-image
                repository profile
                #:compressor (lookup-compressor "none")
                ;; The final metadata uses the wrapped package directly.
                #:entry-point "bin/veles"
                #:symlinks
                (list
                 (list "/etc/ssl/certs/ca-bundle.crt"
                       '-> "etc/ssl/certs/ca-certificates.crt")
                 (list "/etc/passwd" '-> "etc/passwd")
                 (list "/etc/group" '-> "etc/group")
                 (list "/etc/nsswitch.conf" '-> "etc/nsswitch.conf")
                 (list "/bin/sh" '-> "bin/sh"))
                #:extra-options (list #:image-tag repository)))))))
    (computed-file
     (string-append "docker-image-" repository ".tar.gz")
     (with-imported-modules
       (source-module-closure
        '((guix build utils) (veles-agent oci-config))
        #:select? (lambda (name)
                    (or (equal? name '(veles-agent oci-config))
                        (memq (car name) '(guix gnu)))))
       (with-extensions (list guile-json-3)
       #~(begin
           (use-modules (guix build utils)
                        (json)
                        (veles-agent oci-config)
                        (srfi srfi-1)
                        (ice-9 match))
           (setenv "PATH"
                   (string-append #$(file-append tar "/bin") ":"
                                  #$(file-append gzip "/bin")))
           (mkdir "image")
           (with-directory-excursion "image"
             (invoke "tar" "-xf" #$base)
             (define (profile-path runtime)
               (let ((entry (assoc-ref runtime "entrypoint")))
                 (unless (and (vector? entry) (> (vector-length entry) 0))
                   (error "stock image has no profile entrypoint"))
                 (let ((path (vector-ref entry 0))
                       (suffix "/bin/veles"))
                   (unless (string-suffix? suffix path)
                     (error "unexpected stock entrypoint" path))
                   (string-drop-right path (string-length suffix)))))
             (define (field name alist)
               (let ((value (assoc-ref alist name)))
                 (unless value (error "image metadata lacks field" name))
                 value))
             (let* ((config (call-with-input-file "config.json" json->scm))
                    (final-config
                     (oci-config config '#$environment '#$command '#$labels
                                 #$port #$home #$image
                                 (profile-path (assoc-ref config "config"))))
                    (manifest (call-with-input-file "manifest.json" json->scm))
                    (entry (vector-ref manifest 0))
                    (layers (field "Layers" entry))
                    (layer-id (dirname (vector-ref layers 0))))
               (call-with-output-file "config.json"
                 (lambda (out)
                   (scm->json final-config out)))
               (call-with-output-file "manifest.json"
                 (lambda (out)
                   (scm->json
                    (vector
                     (append
                      (filter (lambda (field)
                                (not (member (car field)
                                             '("Config" "RepoTags"))))
                              (vector-ref manifest 0))
                      (list
                       (cons "Config" "config.json")
                       (cons "RepoTags"
                             (vector
                              (string-append #$repository ":" #$tag))))))
                    out)))
               ;; Pack treats its repository argument as an untagged name.
               ;; Preserve its layer ID but write the exact deployment tag.
               (call-with-output-file "repositories"
                 (lambda (out)
                   (scm->json
                    (list
                     (cons #$repository
                           (list
                            (cons (string->symbol #$tag) layer-id))))
                    out)))
               ;; The layer members and their names are untouched.  Normalize
               ;; the metadata's filesystem metadata before rebuilding the
               ;; outer archive; gzip -n keeps its own header deterministic.
               (for-each
                (lambda (file)
                  (when (member (basename file)
                                '("config.json" "manifest.json"
                                  "repositories"))
                    (chmod file #o644)
                    (utime file 1 1)))
                (find-files "."))
               (invoke "tar" "--sort=name" "--format=gnu" "--mtime=@1"
                       "--owner=0" "--group=0" "--numeric-owner"
                       "-cf" "../image.tar" ".")
               (invoke "gzip" "-9n" "../image.tar")
               (copy-file "../image.tar.gz" #$output)))))))))



(define* (make-veles-oci-images #:key veles version revision)
  "Return the gateway and signer images, parallel to the Nix outputs."
  (let* ((short (if (> (string-length revision) 7)
                    (string-take revision 7) revision))
         (tag (string-append version "-" short))
         (source "veles-agent (local build, not pushed)")
         (common `(("org.opencontainers.image.version" . ,tag)
                   ("org.opencontainers.image.revision" . ,revision)
                   ("org.opencontainers.image.source" . ,source))))
    `((ociImage
       . ,(oci-metadata
           veles (list veles curl iproute less busybox tcl-8.6.16 podman-remote)
           (append '(("VELES_HOME" . "/opt/data") ("HOME" . "/opt/data")
                     ("LANG" . "C.UTF-8") ("LC_ALL" . "C.UTF-8")
                     ("VELES_DESKTOP_PORT" . "8642") ("A2A_PORT" . "9900")))
           '("gateway" "run")
           (append `(("org.opencontainers.image.title" . "Veles Agent")
                     ("org.opencontainers.image.description"
                      . "Rust core + Tcl scripting AI agent framework"))
                   common)
           "9900/tcp" "/opt/data" #:repository "veles-agent" #:tag tag))
      (ociSignerImage
       . ,(oci-metadata
           veles '()
           (append '(("HOME" . "/opt/signer")
                     ("VELES_HOME" . "/opt/signer/home")
                     ("LANG" . "C.UTF-8") ("LC_ALL" . "C.UTF-8")))
           '("signer" "run" "--dir" "/opt/signer")
           (append `(("org.opencontainers.image.title"
                      . "Veles ticket signer")) common)
           "9911/tcp" "/opt/signer" #:repository "veles-signer" #:tag tag)))))
