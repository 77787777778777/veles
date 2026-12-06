;;; Linux-libre guest kernel for the Firecracker backend.
;;; The guest has no initrd, so the devices and console must be built in.

(define-module (veles-agent kernel)
  #:use-module (guix packages)
  #:use-module (guix gexp)
  #:use-module ((guix utils) #:select (substitute-keyword-arguments))
  #:use-module ((gnu packages base) #:select (binutils))
  #:use-module ((gnu packages linux)
                #:select (linux-libre-version
                          linux-libre-gnu-revision
                          linux-libre-source))
  #:use-module (rnrs io ports)
  #:export (firecracker-kernel
            firecracker-kernel-check))

(define firecracker-config-options
  '(("CONFIG_VIRTIO" . #t)
    ("CONFIG_VIRTIO_PCI" . #t)
    ("CONFIG_VIRTIO_MMIO" . #t)
    ("CONFIG_VIRTIO_MMIO_CMDLINE_DEVICES" . #t)
    ("CONFIG_VIRTIO_BLK" . #t)
    ("CONFIG_EXT4_FS" . #t)
    ("CONFIG_SERIAL_8250" . #t)
    ("CONFIG_SERIAL_8250_CONSOLE" . #t)
    ("CONFIG_SERIO_I8042" . #t)
    ("CONFIG_KEYBOARD_ATKBD" . #t)))

(define (firecracker-kernel-copy kernel)
  "Copy and strip the built kernel directory's ELF, retaining its config."
  (with-imported-modules '((guix build utils))
    #~(begin
        (use-modules (guix build utils))
        (mkdir #$output)
        ;; Retain evidence of the config that produced the ELF, not just
        ;; the requested overrides.  Firecracker needs the ELF itself.
        (copy-file (string-append #$kernel "/.config")
                   (string-append #$output "/.config"))
        (copy-file (string-append #$kernel "/vmlinux")
                   (string-append #$output "/vmlinux"))
        ;; copy-file preserves the store's read-only mode; strip needs a
        ;; writable destination, as the Nix wrapper's chmod +w provides.
        (chmod (string-append #$output "/vmlinux") #o755)
        (invoke #$(file-append binutils "/bin/strip") "--strip-debug"
                (string-append #$output "/vmlinux")))))

;; Follow the distribution's own kernel definitions through their private
;; constructor: it selects kernel-config and appends the extra options.
;; The exported customize-linux instead replaces configure with a saved
;; defconfig edit and verification, a different configuration path.
(define (firecracker-kernel)
  "Return a linux-libre guest kernel with Firecracker devices built in."
  (let* ((kernel
          ((@@ (gnu packages linux) make-linux-libre*)
          linux-libre-version
          linux-libre-gnu-revision
          linux-libre-source
          '("x86_64-linux")
          #:configuration-file (@@ (gnu packages linux) kernel-config)
          #:extra-options firecracker-config-options))
         (kernel-with-vmlinux
          (package
            (inherit kernel)
            (arguments
             (substitute-keyword-arguments (package-arguments kernel)
               ((#:phases phases)
                #~(modify-phases #$phases
                    (add-after 'install 'install-vmlinux
                      (lambda* (#:key outputs #:allow-other-keys)
                        (install-file "vmlinux"
                                      (assoc-ref outputs "out")))))))))))
    (computed-file
     "veles-firecracker-vmlinux"
     (firecracker-kernel-copy kernel-with-vmlinux))))

(define* (firecracker-kernel-check kernel #:key (mutate-config? #f))
  "Check the built config and ELF, with a fail-closed config probe."
  (computed-file
   (if mutate-config?
       "veles-firecracker-kernel-config-mutation-check"
       "veles-firecracker-kernel-check")
   (with-imported-modules '((guix build utils))
    #~(begin
       (use-modules (guix build utils)
                    (ice-9 binary-ports)
                    (ice-9 textual-ports))
       (let* ((kernel #$kernel)
              (config-file (if #$mutate-config?
                               "mutated.config"
                               (string-append kernel "/.config")))
              (vmlinux (string-append kernel "/vmlinux"))
              (required '#$(map car firecracker-config-options)))
         (when #$mutate-config?
           (copy-file (string-append kernel "/.config") config-file)
           (substitute* config-file (("CONFIG_EXT4_FS=y") "CONFIG_EXT4_FS=m"))
           (unless (string-contains
                    (call-with-input-file config-file get-string-all)
                    "CONFIG_EXT4_FS=m\n")
             (error "kernel mutation did not change CONFIG_EXT4_FS")))
         (for-each
          (lambda (option)
            (let ((config (call-with-input-file config-file get-string-all)))
              (unless (string-contains config (string-append option "=y\n"))
                (error (string-append
                        "Firecracker kernel option is not built in: " option)))))
          required)
         (unless (file-exists? vmlinux)
           (error "Firecracker kernel has no vmlinux"))
         ;; The installed file must still be an ELF after strip-debug.
         (let ((magic (call-with-input-file vmlinux
                        (lambda (port)
                          (get-bytevector-n port 4)))))
           (unless (equal? magic #vu8(127 69 76 70))
             (error "Firecracker vmlinux is not an ELF image")))
         (call-with-output-file #$output
           (lambda (port)
             (format port "~a\n" "Firecracker kernel config and vmlinux passed")
             (format port "vmlinux bytes: ~a\n"
                     (stat:size (stat vmlinux))))))))))
