;;; Guest filesystem artifacts for veles' nspawn and Firecracker backends.
;;; These are independent guest trees, not links into the host's store.
;;; The two roots correspond to nix/sandbox-artifacts.nix's guestPkgs.

(define-module (veles-agent sandbox)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module ((guix modules) #:select (source-module-closure
                                         guix-module-name?))
  #:use-module ((gnu packages busybox) #:select (busybox))
  #:use-module ((gnu packages linux) #:select (e2fsprogs fakeroot))
  #:use-module ((gnu packages check) #:select (libfaketime))
  #:use-module ((gnu packages virtualization) #:select (bubblewrap))
  #:use-module ((veles-agent packages) #:select (tcl-8.6.16))
  #:use-module (ice-9 match)
  #:use-module (srfi srfi-1)
  #:export (nspawn-rootfs
            firecracker-rootfs
            nspawn-rootfs-check
            firecracker-rootfs-check))


(define (guest-imported-modules)
  "Return the local guest builder and store-copy's required imports."
  (append
   '((veles-agent sandbox-build))
   (source-module-closure '((guix build store-copy))
                          #:select?
                          (lambda (module)
                            (and (guix-module-name? module)
                                 (not (equal?
                                       module '(guix store deduplication))))))))

(define (nspawn-rootfs)
  "Return the directory root filesystem used by the nspawn backend."
  (computed-file
   "veles-nspawn-rootfs"
   (with-imported-modules (guest-imported-modules)
     #~(begin
         (use-modules (guix build store-copy)
                      (veles-agent sandbox-build))
         (mkdir #$output)
         (populate-store '("tcl-closure" "busybox-closure") #$output
                         #:deduplicate? #f)
         (populate-guest-tree #$output #$tcl-8.6.16 #$busybox)))
   #:options
   `(#:references-graphs (("tcl-closure" ,tcl-8.6.16)
                         ("busybox-closure" ,busybox)))))

(define (firecracker-rootfs init-script)
  "Return the read-only ext4 root filesystem for a Firecracker guest."
  (computed-file
   "ext4-fs.img"
   (with-imported-modules (guest-imported-modules)
     #~(begin
         (use-modules (guix build utils)
                      (guix build store-copy)
                      (veles-agent sandbox-build)
                      (ice-9 match)
                      (ice-9 popen)
                      (ice-9 textual-ports)
                      (srfi srfi-1))
         (define root (string-append (getcwd) "/root-image"))
         (mkdir-p root)
         (populate-store '("tcl-closure" "busybox-closure") root
                         #:deduplicate? #f)
         (populate-guest-tree root #$tcl-8.6.16 #$busybox)
         (copy-file #$init-script (string-append root "/sbin/init"))
         (chmod (string-append root "/sbin/init") #o755)
         ;; populate-store preserves the store mtime but the copy's atime
         ;; is the time at which mke2fs reads the file.  Normalize both
         ;; before creating the image so the copied inode metadata is fixed.
         (for-each
          (lambda (file)
            (utime file 2208988800 2208988800 0 0 AT_SYMLINK_NOFOLLOW))
          (find-files root #:directories? #t))
         ;; This is the sizing policy of Nix's make-ext4-fs.nix: estimate
         ;; data in 4096-byte units with a 20% margin, allow two such units
         ;; per inode, round to MiB, shrink the filesystem, and add 16 MiB
         ;; of slack.  mke2fs chooses the filesystem's actual block size.
         (let* ((inodes
                 (length (find-files root #:directories? #t)))
                (data-bytes
                 (fold
                  (lambda (file total)
                    (if (eq? 'regular (stat:type (lstat file)))
                        (+ total (stat:size (lstat file)))
                        total))
                  0 (find-files root)))
                (blocks (inexact->exact
                         (floor (* 1.20 (/ data-bytes 4096)))))
                (bytes (+ (* 2 4096 inodes) (* 4096 blocks)))
                (mib (* 1024 1024))
                (rounded (* mib (ceiling (/ bytes mib)))))
           (format #t "Creating ext4 rootfs: ~a inodes, ~a bytes\n"
                   inodes rounded)
           (close-port (open-output-file #$output))
           (truncate-file #$output rounded))
         (setenv "EXT2FS_NO_MTAB_OK" "yes")
         (setenv "TZ" "UTC")
         ;; e2fsprogs reads SOURCE_DATE_EPOCH into its filesystem clock,
         ;; including the inode timestamps written by resize2fs.  A fixed
         ;; 2040 date is used for every copied file; an earlier 2000 trial
         ;; had differing inode atime and mtime values between two builds.
         (setenv "SOURCE_DATE_EPOCH" "2208988800")
         ;; Every e2fsprogs command sees the same stopped clock.  In
         ;; particular resize2fs must not write the real build time.
         (define (e2fs-tool program . arguments)
           (apply invoke #$(file-append libfaketime "/bin/faketime")
                  "-f" "@2040-01-01 00:00:00 x1,0"
                  (string-append #$(file-append e2fsprogs "/sbin/")
                                 "/" program)
                  arguments))
         (invoke #$(file-append libfaketime "/bin/faketime")
                 "-f" "@2040-01-01 00:00:00 x1,0"
                 #$(file-append fakeroot "/bin/fakeroot")
                 #$(file-append e2fsprogs "/sbin/mke2fs")
                 "-t" "ext4" "-L" "veles-fc-root"
                 "-U" "44444444-4444-4444-8888-888888888888"
                 ;; e2fsprogs 1.47.2 accepts this fixed hash seed.  Its
                 ;; directory hash would otherwise be random per build.
                 "-E" "hash_seed=44444444-4444-4444-8888-888888888888"
                 "-d" root #$output)
         (e2fs-tool "fsck.ext4" "-n" "-f" #$output)
         (e2fs-tool "resize2fs" "-M" #$output)
         (let* ((header
                 (get-string-all
                  (open-input-pipe
                   (string-append
                    #$(file-append e2fsprogs "/sbin/dumpe2fs")
                    " -h " #$output " 2>/dev/null"))))
                (field
                 (lambda (name)
                   (let ((line (find (lambda (line)
                                       (string-prefix? name line))
                                     (string-split header #\newline))))
                     (unless line (error "missing ext4 header" name header))
                     (string->number
                      (string-trim (substring line (string-length name)))))))
                (count (field "Block count:"))
                (size (field "Block size:"))
                (blocks (/ (+ (* count size) (* 16 1024 1024)) size)))
           (e2fs-tool "resize2fs" #$output (number->string blocks)))
         (format #t "Firecracker rootfs: ~a bytes\n" (stat:size (stat #$output)))))
   #:options
   `(#:references-graphs (("tcl-closure" ,tcl-8.6.16)
                         ("busybox-closure" ,busybox)))))

(define* (guest-tree-check rootfs #:key (mutate? #f) (name "nspawn")
                           init-script image (mutate-init? #f))
  (define (image-gexp fragment)
    (if image fragment #~()))
  (define (init-gexp fragment)
    (if init-script fragment #~()))
  (define error-prefix
    (if image
        #~(string-append #$name " rootfs check failed")
        "nspawn rootfs check failed"))
  (define success-text
    (if image
        #~(string-append #$name " rootfs structure and copied closure passed\n")
        "nspawn rootfs structure and copied closure passed\n"))
  (computed-file
   (cond
    (mutate-init?
     (string-append "veles-" name "-rootfs-init-mutation-check"))
    (mutate?
     (string-append "veles-" name "-rootfs-mutation-check"))
    (else (string-append "veles-" name "-rootfs-check")))
   (with-imported-modules (guest-imported-modules)
     #~(begin
         (use-modules (guix build utils)
                      (guix build store-copy)
                      (ice-9 ftw)
                      (ice-9 match)
                      (ice-9 popen)
                      (ice-9 textual-ports)
                      (srfi srfi-1))
         (define root #$rootfs)
         #$@(image-gexp
            #~(
                (invoke #$(file-append e2fsprogs "/sbin/fsck.ext4")
                        "-n" "-f" #$image)
                (let ((header
                       (get-string-all
                        (open-input-pipe
                         (string-append
                          #$(file-append e2fsprogs "/sbin/dumpe2fs")
                          " -h " #$image " 2>/dev/null")))))
                  (unless (string-contains
                           header
                           "Filesystem volume name:   veles-fc-root")
                    (error "wrong Firecracker ext4 label" header))
                  (unless (string-contains
                           header
                           "Filesystem UUID:          44444444-4444-4444-8888-888888888888")
                    (error "wrong Firecracker ext4 UUID" header)))
                (mkdir "extracted")
                (invoke #$(file-append fakeroot "/bin/fakeroot")
                        #$(file-append e2fsprogs "/sbin/debugfs")
                        "-R" "rdump / extracted" #$image)
                (set! root (string-append (getcwd) "/extracted"))))
         #$@(if init-script
                #~(
                   (when #$mutate-init?
                     (call-with-output-file
                         (string-append root "/sbin/init")
                       (lambda (port)
                         (display "#!/bin/sh\nexit 99\n" port)))))
                #~())
         (when #$mutate?
           (copy-recursively root "mutated-root" #:follow-symlinks? #f)
           (for-each
            (lambda (file)
              (when (eq? 'directory (stat:type (lstat file)))
                (make-file-writable file)))
            (find-files "mutated-root" #:directories? #t))
           (set! root (string-append (getcwd) "/mutated-root"))
           (let ((missing (string-append root #$busybox)))
             (for-each
              (lambda (file)
                (when (eq? 'directory (stat:type (lstat file)))
                  (make-file-writable file)))
              (find-files missing #:directories? #t))
             (delete-file-recursively missing)))
         (define (path . parts)
           (string-join (cons root parts) "/"))
         (define (text name)
           (call-with-input-file (path name) get-string-all))
         (define (expect condition . detail)
           (unless condition
             (apply error #$error-prefix detail)))
         (for-each
          (lambda (name)
            (expect (eq? 'directory (stat:type (stat (path name))))
                    "not a directory" name))
          '("usr" "usr/bin" "usr/lib" "etc" "proc" "sys" "dev"
            "tmp" "run" "work" "sbin" "gnu/store"))
         (expect (string=? "usr/bin" (readlink (path "bin")))
                 "/bin is not usr/bin")
         (expect (string=? (text "usr/lib/os-release")
                           "NAME=\"veles-sandbox\"\nID=veles-sandbox\nVERSION_ID=\"1\"\nPRETTY_NAME=\"veles sandbox rootfs\"\n")
                 "os-release differs")
         (expect (string=? "../usr/lib/os-release"
                           (readlink (path "etc/os-release")))
                 "etc/os-release link differs")
         (expect (string=? (text "etc/passwd")
                           "root:x:0:0:root:/work:/bin/sh\n")
                 "root passwd differs")
         (expect (string=? (text "etc/group") "root:x:0:\n")
                 "root group differs")
         #$@(init-gexp
            #~(
               (let ((init (path "sbin/init")))
                 (expect (and (file-exists? init)
                              (= #o755 (logand #o777 (stat:mode (stat init)))))
                         "guest init is not an executable mode 0755 file")
                 (expect (string=? (call-with-input-file init get-string-all)
                                   (call-with-input-file #$init-script
                                     get-string-all))
                         "guest init bytes differ from the repository script"))))
         (for-each
          (lambda (package)
            (for-each
             (lambda (subdirectory)
               (let ((directory (string-append package "/" subdirectory)))
                 (when (file-exists? directory)
                   (for-each
                    (lambda (name)
                      (unless (member name '("." ".."))
                        (let* ((source (string-append directory "/" name))
                               (link (path "usr/bin" name)))
                          (when (file-exists? source)
                            (expect (eq? 'symlink (stat:type (lstat link)))
                                    "missing program link" name)
                            (expect (string=? (canonicalize-path source)
                                              (readlink link))
                                    "program link target differs" name)))))
                    (scandir directory)))))
             '("bin" "sbin")))
          (list #$tcl-8.6.16 #$busybox))
         (for-each
          (lambda (name)
            (let ((link (path "usr/bin" name)))
              (expect (eq? 'symlink (stat:type (lstat link)))
                      "missing BusyBox applet link" name)
              (expect (string=? (readlink link)
                                (string-append #$busybox "/bin/busybox"))
                      "wrong BusyBox applet target" name)))
          '("mount" "umount" "poweroff" "halt" "sync" "sh"))
         ;; Every item in both input graphs must be in the guest's store.
         ;; Prefix absolute link targets with ROOT: following them in the
         ;; build namespace could accidentally see the host's store instead.
         (define items
           (delete-duplicates
            (append-map
             (lambda (graph)
               (map store-info-item
                    (call-with-input-file graph read-reference-graph)))
             '("tcl-closure" "busybox-closure"))))
         (for-each
          (lambda (item)
            (expect (file-exists? (string-append root item))
                    "closure item absent from guest store" item))
          items)
         (for-each
          (lambda (name)
            (let ((link (path "usr/bin" name)))
              (expect (eq? 'symlink (stat:type (lstat link)))
                      "not a link" name)
              (let ((target (readlink link)))
                (expect (string-prefix? "/gnu/store/" target)
                        "not a guest store link" name target)
                (expect (file-exists? (string-append root target))
                        "link target absent from guest store" name target))))
          (scandir (path "usr/bin")
                   (lambda (name) (not (member name '("." ".."))))))
         (define bwrap
           (string-append #$bubblewrap "/bin/bwrap"))
         (define (guest . arguments)
           (apply invoke bwrap "--unshare-all" "--die-with-parent"
                  "--ro-bind" root "/" "--dev" "/dev" "--proc" "/proc"
                  "--setenv" "PATH" "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
                  "--setenv" "HOME" "/work" "--setenv" "TMPDIR" "/work"
                  "--chdir" "/work" arguments))
         ;; No host store or host /usr is bound into this namespace.  A
         ;; missing interpreter, shared library, or Tcl library fails here.
         (guest "/usr/bin/busybox" "test" "!" "-e" #$bubblewrap)
         #$@(init-gexp #~((guest "/usr/bin/sh" "-n" "/sbin/init")))
         (mkdir "guest-work")
         (call-with-output-file "guest-work/check.tcl"
           (lambda (port) (display "puts [expr {6 * 7}]\n" port)))
         (let ((pipe
                (open-pipe* OPEN_READ
                            bwrap "--unshare-all" "--die-with-parent"
                            "--ro-bind" root "/" "--dev" "/dev" "--proc" "/proc"
                            "--bind" (string-append (getcwd) "/guest-work")
                            "/work" "--chdir" "/work" "/usr/bin/tclsh"
                            "/work/check.tcl")))
           (let ((answer (get-string-all pipe)))
             (let ((status (close-pipe pipe)))
               (expect (zero? (status:exit-val status))
                       "guest Tcl process failed" status))
             (expect (string=? "42\n" answer)
                     "guest Tcl arithmetic returned the wrong result" answer)))
         (guest "/usr/bin/sh" "-c"
                "test \"$(/usr/bin/busybox echo guest-sh)\" = guest-sh")
         (for-each
          (lambda (applet)
            (guest "/usr/bin/busybox" applet "--help"))
          '("mount" "umount" "poweroff" "halt" "sync" "sh"))
         (guest "/usr/bin/sh" "-c"
                (string-append
                 "for applet in mount umount poweroff halt sync sh; do "
                 "\"/usr/bin/$applet\" --help >/dev/null 2>&1 || exit 1; done"))
         (call-with-output-file #$output
           (lambda (port)
             #$@(image-gexp
                #~((format port "image bytes: ~a\n"
                           (stat:size (stat #$image)))))
             (display #$success-text port)))))
   #:options
   `(#:references-graphs (("tcl-closure" ,tcl-8.6.16)
                         ("busybox-closure" ,busybox)))))

(define* (nspawn-rootfs-check rootfs #:key (mutate? #f))
  "Check the nspawn directory and its programs in a private root."
  (guest-tree-check rootfs #:mutate? mutate?))

(define* (firecracker-rootfs-check image init-script
                                   #:key (mutate? #f) (mutate-init? #f))
  "Check the raw ext4 image and its extracted guest tree."
  (guest-tree-check #f #:name "firecracker" #:image image
                    #:init-script init-script #:mutate? mutate?
                    #:mutate-init? mutate-init?))
