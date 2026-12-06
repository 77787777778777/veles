;;; Builder-side guest tree population, imported by computed-file builders.
(define-module (veles-agent sandbox-build)
  #:use-module (guix build utils)
  #:use-module (ice-9 ftw)
  #:export (populate-guest-tree))

(define (populate-guest-tree target tcl busybox)
  "Populate TARGET with the common guest filesystem.  TCL and BUSYBOX are
strings naming the two root packages in the build's own store."
  (define (path . parts)
    (string-join (cons target parts) "/"))
  (define (write-file name text)
    (call-with-output-file (path name)
      (lambda (port) (display text port))))
  (define (replace-link source destination)
    ;; Match ln -sf: a package's direct link may also be an explicit BusyBox
    ;; applet below, and replacement must not write through it.
    (when (false-if-exception (lstat destination))
      (delete-file destination))
    (symlink source destination))
  (for-each (lambda (name) (mkdir-p (path name)))
            '("usr/bin" "usr/lib" "etc" "proc" "sys" "dev"
              "tmp" "run" "work" "sbin"))
  (symlink "usr/bin" (path "bin"))
  (for-each
   (lambda (package)
     (for-each
      (lambda (subdirectory)
        (let ((directory (string-append package "/" subdirectory)))
          (when (file-exists? directory)
            (for-each
             (lambda (name)
               (unless (member name '("." ".."))
                 (let ((program (string-append directory "/" name)))
                   (when (file-exists? program)
                     (replace-link (canonicalize-path program)
                                   (path "usr/bin" name))))))
             (scandir directory)))))
      ;; Nix's BusyBox has every applet in bin.  Goonix also installs
      ;; privileged applets in sbin; preserve those names in usr/bin too.
      '("bin" "sbin")))
   (list tcl busybox))
  (for-each
   (lambda (name)
     (replace-link (string-append busybox "/bin/busybox")
                   (path "usr/bin" name)))
   '("mount" "umount" "poweroff" "halt" "sync" "sh"))
  (write-file "usr/lib/os-release"
              "NAME=\"veles-sandbox\"\nID=veles-sandbox\nVERSION_ID=\"1\"\nPRETTY_NAME=\"veles sandbox rootfs\"\n")
  (symlink "../usr/lib/os-release" (path "etc/os-release"))
  (write-file "etc/passwd" "root:x:0:0:root:/work:/bin/sh\n")
  (write-file "etc/group" "root:x:0:\n"))
