;;; The Guix replacement for nix/module.nix.  Home services are the default
;;; workstation form; the system form supplies its account and state root.
;;; No secret is copied into a store item: environment files are read only
;;; when a gateway starts.  The dev tree likewise stays outside the store.
;;;
;;; The guest kernel and rootfs packages belong to step 3(b).  Until then
;;; their explicit paths are accepted, but this service does not pretend to
;;; build them.  Guix has no systemd tmpfiles, ProtectHome or WantedBy:
;;; activation creates the vault, the home service uses Shepherd auto-start,
;;; and systemd's system-unit hardening is not claimed to have an equivalent.

(define-module (veles-agent service)
  #:use-module (guix gexp)
  #:use-module (guix records)
  #:use-module (guix packages)
  #:use-module (gnu services)
  #:use-module (gnu services shepherd)
  #:use-module (gnu system shadow)
  #:use-module (gnu home services)
  #:use-module (gnu home services shepherd)
  #:use-module ((gnu packages admin) #:select (shadow))
  #:use-module (gnu packages golang-crypto)
  #:use-module (gnu packages linux)
  #:use-module (ice-9 match)
  #:use-module (srfi srfi-1)
  #:export (veles-gateway-configuration
            veles-gateway-configuration?
            veles-gateway-configuration-package
            veles-gateway-configuration-enabled?
            veles-gateway-configuration-auto-start?
            veles-gateway-configuration-environment-extra
            veles-gateway-configuration-gateway-enabled?
            veles-gateway-configuration-dev-tree
            veles-gateway-configuration-dev-profile
            veles-gateway-configuration-dev-auto-start?
            veles-gateway-configuration-environment-file
            veles-gateway-configuration-vault-directory
            veles-gateway-configuration-age-cli?
            veles-gateway-configuration-desktop-api?
            veles-gateway-configuration-desktop-host
            veles-gateway-configuration-desktop-port
            veles-gateway-configuration-a2a?
            veles-gateway-configuration-a2a-port
            veles-gateway-configuration-open-firewall?
            veles-gateway-configuration-user
            veles-gateway-configuration-group
            veles-gateway-configuration-state-directory
            veles-gateway-configuration-settings
            veles-gateway-configuration-install-config?
            veles-gateway-configuration-sandbox-backend
            veles-gateway-configuration-sandbox-image
            veles-gateway-configuration-sandbox-kernel
            veles-gateway-configuration-sandbox-network
            veles-gateway-configuration-sandbox-capabilities
            veles-gateway-configuration-sandbox-memory-mb
            veles-gateway-configuration-sandbox-mounts
            veles-gateway-configuration-sandbox-extra-args
            veles-gateway-configuration-environment
            veles-gateway-configuration-file
            veles-gateway-sandbox-toml
            veles-gateway-home-service-type
            veles-gateway-service-type
            veles-gateway-home-shepherd-services
            veles-gateway-shepherd-services
            veles-gateway-home-activation
            veles-gateway-activation
            veles-gateway-profile-packages
            veles-gateway-system-profile-packages
            veles-gateway-accounts
            veles-gateway-etc-files
            veles-gateway-firewall-rules
            veles-gateway-validate
            veles-gateway-runtime-environment))

(define-record-type* <veles-gateway-configuration>
  veles-gateway-configuration make-veles-gateway-configuration
  veles-gateway-configuration?
  (package veles-gateway-configuration-package)
  (enabled? veles-gateway-configuration-enabled? (default #t))
  (auto-start? veles-gateway-configuration-auto-start? (default #f))
  (environment veles-gateway-configuration-environment-extra (default '()))
  (gateway-enabled? veles-gateway-configuration-gateway-enabled?
                    (default #t))
  (dev-tree veles-gateway-configuration-dev-tree (default #f))
  (dev-profile veles-gateway-configuration-dev-profile (default "debug"))
  ;; The Nix module does not auto-start either user unit.  The laptop's
  ;; existing home.scm deliberately starts dev; this field records that
  ;; operator choice rather than silently changing the module default.
  (dev-auto-start? veles-gateway-configuration-dev-auto-start?
                   (default #f))
  (environment-file veles-gateway-configuration-environment-file
                    (default #f))
  (vault-directory veles-gateway-configuration-vault-directory
                   (default #f))
  (age-cli? veles-gateway-configuration-age-cli? (default #t))
  (desktop-api? veles-gateway-configuration-desktop-api? (default #f))
  (desktop-host veles-gateway-configuration-desktop-host
                (default "127.0.0.1"))
  (desktop-port veles-gateway-configuration-desktop-port (default 8642))
  (a2a? veles-gateway-configuration-a2a? (default #f))
  (a2a-port veles-gateway-configuration-a2a-port (default 9900))
  (open-firewall? veles-gateway-configuration-open-firewall? (default #f))
  (user veles-gateway-configuration-user (default "veles"))
  (group veles-gateway-configuration-group (default #f))
  (state-directory veles-gateway-configuration-state-directory
                   (default "/var/lib/veles"))
  ;; A file-like TOML file or a literal string.  It must contain no secrets.
  (settings veles-gateway-configuration-settings (default #f))
  (install-config? veles-gateway-configuration-install-config?
                   (default #f))
  (sandbox-backend veles-gateway-configuration-sandbox-backend
                   (default #f))
  (sandbox-image veles-gateway-configuration-sandbox-image (default #f))
  (sandbox-kernel veles-gateway-configuration-sandbox-kernel (default #f))
  (sandbox-network veles-gateway-configuration-sandbox-network (default #t))
  (sandbox-capabilities veles-gateway-configuration-sandbox-capabilities
                        (default "drop"))
  (sandbox-memory-mb veles-gateway-configuration-sandbox-memory-mb
                     (default 256))
  ;; Each mount is (host container "ro"/"rw").
  (sandbox-mounts veles-gateway-configuration-sandbox-mounts (default '()))
  (sandbox-extra-args veles-gateway-configuration-sandbox-extra-args
                      (default '())))

(define (veles-gateway-validate configuration home?)
  (when (veles-gateway-configuration-enabled? configuration)
   (let ((backend (veles-gateway-configuration-sandbox-backend configuration))
        (mounts (veles-gateway-configuration-sandbox-mounts configuration)))
    (unless (member (veles-gateway-configuration-dev-profile configuration)
                    '("debug" "release"))
      (error "gateway dev profile must be debug or release"))
    (when (and backend
               (not (member backend
                            '("native" "host" "podman" "nspawn"
                              "firecracker" "jail"))))
      (error "unknown veles sandbox backend" backend))
    (unless (member (veles-gateway-configuration-sandbox-capabilities
                     configuration) '("drop" "default"))
      (error "sandbox capabilities must be drop or default"))
    (unless (and (integer? (veles-gateway-configuration-sandbox-memory-mb
                            configuration))
                 (> (veles-gateway-configuration-sandbox-memory-mb
                     configuration) 0))
      (error "sandbox memory must be a positive integer"))
    (for-each
     (match-lambda
       ((host container mode)
        (unless (and (string-prefix? "/" host)
                     (string-prefix? "/" container)
                     (member mode '("ro" "rw")))
          (error "sandbox mount needs absolute paths and ro/rw mode"
                 (list host container mode))))
       (mount (error "sandbox mount must be (host container mode)" mount)))
     mounts)
    (when (and (equal? backend "firecracker")
               (veles-gateway-configuration-sandbox-network configuration))
      (error "firecracker has no networking; set sandbox-network to #f"))
    (when (and (equal? backend "firecracker") (pair? mounts))
      (error "firecracker cannot mount host paths; use podman or nspawn"))
    (when (and (member backend '("nspawn" "firecracker"))
               (not (veles-gateway-configuration-sandbox-image configuration)))
      (error (if (equal? backend "nspawn")
                 "nspawn rootfs image is required until step 3(b)"
                 "firecracker rootfs image is required until step 3(b)")))
    (when (and (equal? backend "firecracker")
               (not (veles-gateway-configuration-sandbox-kernel configuration)))
      (error "firecracker guest kernel is required until step 3(b)"))
    (for-each
     (lambda (entry)
       (unless (and (pair? entry) (string? (car entry)) (string? (cdr entry)))
         (error "extra environment entries must be (name . value) strings"
                entry)))
     (veles-gateway-configuration-environment-extra configuration))
    (when (and (not home?) (veles-gateway-configuration-dev-tree configuration))
      (error "the dev gateway is a home service, not a system service"))
    (when (and (veles-gateway-configuration-enabled? configuration)
               (not home?)
               (not (veles-gateway-configuration-settings configuration))
               (not (veles-gateway-configuration-environment-file configuration)))
      (error "system gateway needs settings or an environment file"))
    (let ((settings (veles-gateway-configuration-settings configuration)))
      (when (and backend (string? settings)
                 (string-contains settings "[sandbox]"))
        (error "settings must not contain [sandbox] with sandbox-backend")))
    (when (and (not (veles-gateway-configuration-gateway-enabled? configuration))
               (or (veles-gateway-configuration-desktop-api? configuration)
                   (veles-gateway-configuration-a2a? configuration)))
      (error "desktop/A2A environment needs an enabled gateway")))))

(define (veles-gateway-configuration-environment configuration home?)
  (append
   (list "LANG=C.UTF-8" "LC_ALL=C.UTF-8")
   (if (veles-gateway-configuration-desktop-api? configuration)
       (list (string-append
              "VELES_DESKTOP_HOST="
              (veles-gateway-configuration-desktop-host configuration))
             (string-append
              "VELES_DESKTOP_PORT="
              (number->string
               (veles-gateway-configuration-desktop-port configuration))))
       '())
   (if (veles-gateway-configuration-a2a? configuration)
       (list (string-append "A2A_PORT="
                            (number->string
                             (veles-gateway-configuration-a2a-port
                              configuration))))
       '())
   (if (veles-gateway-configuration-vault-directory configuration)
       (list (string-append
              "VELES_VAULT_DIR="
              (veles-gateway-configuration-vault-directory configuration)))
       '())
   (if home?
       '()
       (list (string-append
              "VELES_HOME="
              (veles-gateway-configuration-state-directory configuration))
             (string-append
              "HOME="
              (veles-gateway-configuration-state-directory configuration))
             (string-append
              "USER=" (veles-gateway-configuration-user configuration))
             (string-append
              "LOGNAME=" (veles-gateway-configuration-user configuration))))))

(define (toml-quote value)
  (string-append "\""
                 (string-join
                  (map (lambda (character)
                         (case character
                           ((#\\) "\\\\")
                           ((#\") "\\\"")
                           ((#\newline) "\\n")
                           (else (string character))))
                       (string->list value)) "")
                 "\""))

(define (toml-array values)
  (string-append "[" (string-join (map toml-quote values) ", ") "]"))

(define (veles-gateway-sandbox-toml configuration)
  (let ((backend (veles-gateway-configuration-sandbox-backend configuration))
        (image (veles-gateway-configuration-sandbox-image configuration))
        (kernel (veles-gateway-configuration-sandbox-kernel configuration)))
    (if (not backend)
        ""
        (string-append
         "[sandbox]\n"
         "backend = " (toml-quote backend) "\n"
         (cond
          (image (string-append "image = " (toml-quote image) "\n"))
          ((not (member backend '("nspawn" "firecracker")))
           "image = \"veles-sandbox:latest\"\n")
          ;; These two artifacts are required by validation until step 3(b)
          ;; supplies their packages and stable paths.
          (else ""))
         "network = " (if (veles-gateway-configuration-sandbox-network
                           configuration) "true" "false") "\n"
         "capabilities = "
         (toml-quote (veles-gateway-configuration-sandbox-capabilities
                      configuration)) "\n"
         "memory_mb = " (number->string
                         (veles-gateway-configuration-sandbox-memory-mb
                          configuration)) "\n"
         (let ((mounts (veles-gateway-configuration-sandbox-mounts configuration)))
           (if (null? mounts)
               "mounts = []\n"
               (apply string-append
                      (map (match-lambda
                             ((host container mode)
                              (string-append
                               "[[sandbox.mounts]]\n"
                               "container = " (toml-quote container) "\n"
                               "host = " (toml-quote host) "\n"
                               "mode = " (toml-quote mode) "\n")))
                           mounts))))
         "extra_args = "
         (toml-array (veles-gateway-configuration-sandbox-extra-args
                      configuration)) "\n"
         (if (and kernel (equal? backend "firecracker"))
             (string-append "kernel_path = " (toml-quote kernel) "\n") "")))))

(define (veles-gateway-configuration-file configuration)
  (veles-gateway-validate configuration #t)
  (let ((settings (veles-gateway-configuration-settings configuration)))
    (computed-file
     "veles-config.toml"
     #~(call-with-output-file #$output
         (lambda (port)
             (let ((settings
                    #$(cond ((not settings) "")
                            ((string? settings) settings)
                            (else
                             #~(call-with-input-file #$settings
                                 (@ (ice-9 textual-ports) get-string-all))))))
             (when (and #$(and (veles-gateway-configuration-sandbox-backend
                                configuration)
                               (not (string? settings)))
                        (string-contains settings "[sandbox]"))
               (error "settings must not contain [sandbox] with sandbox-backend"))
             (display settings port)
             (unless (or (string-null? settings)
                         (string-suffix? "\n" settings))
               (newline port))
             (display #$(veles-gateway-sandbox-toml configuration) port)))))))

(define (log-file name)
  #~(string-append (or (getenv "XDG_STATE_HOME")
                       (string-append (getenv "HOME") "/.local/state"))
                   "/log/" #$name ".log"))

(define (dev-program configuration)
  (let ((tree (veles-gateway-configuration-dev-tree configuration))
        (profile (veles-gateway-configuration-dev-profile configuration)))
    (and tree
         #~(string-append
            #$(if (string-prefix? "/" tree)
                  tree
                  #~(string-append (getenv "HOME") "/" #$tree))
            "/target/" #$profile "/veles"))))

(define (veles-gateway-runtime-environment configuration home?)
  #~(let ((environment-file
           #$(veles-gateway-configuration-environment-file configuration)))
      (let ((file-variables
             (if environment-file
                 (begin
                   (unless (file-exists? environment-file)
                     (error "veles environment file does not exist"
                            environment-file))
                   (call-with-input-file environment-file
                     (lambda (port)
                       (let loop ((line (read-line port)) (result '()))
                         (if (eof-object? line)
                             result
                             (let* ((line (string-trim-both line))
                                    (line (if (string-prefix? "export " line)
                                              (string-drop line 7) line))
                                    (equals (string-index line #\=)))
                               (loop
                                (read-line port)
                                (if (and equals (> equals 0)
                                         (not (string-prefix? "#" line))
                                         (not (string-prefix? ";" line)))
                                    (let* ((name (string-trim-both
                                                  (string-take line equals)))
                                           (value (string-trim-both
                                                   (string-drop line
                                                                (+ equals 1))))
                                           (length (string-length value))
                                           (value
                                            (if (and (>= length 2)
                                                     (or (and (char=? (string-ref value 0) #\")
                                                              (char=? (string-ref value (- length 1)) #\"))
                                                         (and (char=? (string-ref value 0) #\')
                                                              (char=? (string-ref value (- length 1)) #\'))))
                                                (substring value 1 (- length 1))
                                                value)))
                                      (let ((entry (string-append name "=" value)))
                                        (cons entry
                                              (filter (lambda (old)
                                                        (not (string-prefix?
                                                              (string-append name "=")
                                                              old)))
                                                      result))))
                                    result))))))))
                 '())))
        (define (name entry)
          (string-take entry (string-index entry #\=)))
        (let ((base
               (append
                '#$(veles-gateway-configuration-environment configuration home?)
                '#$(map (lambda (entry)
                          (string-append (car entry) "=" (cdr entry)))
                        (veles-gateway-configuration-environment-extra
                         configuration)))))
          (append
           ;; The parser has already applied last-value-wins within the
           ;; environment file.  File values override generated/inherited ones.
           (filter (lambda (entry)
                     (not (member (name entry) (map name file-variables))))
                   (append
                    base
                    (filter (lambda (entry)
                              (not (member (name entry) (map name base))))
                            (environ))))
           file-variables)))))

(define (start-service configuration program home? name dev?)
  #~(lambda args
      (let ((program #$program))
        #$(if dev?
              #~(unless (and (file-exists? program)
                             (not (zero? (logand (stat:mode (stat program))
                                                 #o111))))
                  (let ((tree (dirname (dirname (dirname program)))))
                    (format (current-error-port)
                            "veles-gateway-dev: ~a is missing or not executable.~%"
                            program)
                    (format (current-error-port)
                            "Build it first: cd ~a && cargo build~%" tree)
                    (error "veles-gateway-dev preflight failed")))
              '(begin #t))
        (apply
         (make-forkexec-constructor
          (list program "gateway" "run")
          #:environment-variables #$(veles-gateway-runtime-environment configuration home?)
          #:log-file #$(if home?
                           (log-file name)
                           "/var/log/veles-gateway.log")
          #:user #$(and (not home?)
                        (veles-gateway-configuration-user configuration))
          #:group #$(and (not home?)
                         (configuration-group configuration))
          #:directory #$(if home?
                            #~(getenv "HOME")
                            (veles-gateway-configuration-state-directory
                             configuration)))
         args))))

(define (configuration-group configuration)
  (or (veles-gateway-configuration-group configuration)
      (veles-gateway-configuration-user configuration)))

(define (production-service configuration home?)
  (shepherd-service
   (documentation "Veles Agent gateway (the packaged veles).")
   (provision '(veles-gateway))
   (requirement (if home? '() '(networking user-processes)))
   (modules (append %default-modules '((ice-9 rdelim))))
   (auto-start? (if home?
                    (veles-gateway-configuration-auto-start? configuration)
                    #t))
   (respawn? #t)
   (respawn-delay 5)
   (start (start-service configuration
                         (file-append
                          (veles-gateway-configuration-package configuration)
                          "/bin/veles")
                         home? "veles-gateway" #f))
   (stop #~(make-kill-destructor SIGTERM #:grace-period 30))))

(define (development-service configuration)
  (let ((program (dev-program configuration)))
    (shepherd-service
     (documentation "Veles Agent gateway (dev tree).")
     (provision '(veles-gateway-dev))
     (modules (append %default-modules '((ice-9 rdelim))))
     (auto-start? (veles-gateway-configuration-dev-auto-start? configuration))
     (respawn? #t)
     (respawn-delay 5)
     (start (start-service configuration program #t
                           "veles-gateway-dev" #t))
     (stop #~(make-kill-destructor SIGTERM #:grace-period 30)))))

(define (veles-gateway-home-shepherd-services configuration)
  (when (and (veles-gateway-configuration-enabled? configuration)
             (veles-gateway-configuration-install-config? configuration))
    (error "install-config is system only"))
  (veles-gateway-validate configuration #t)
  (if (and (veles-gateway-configuration-enabled? configuration)
           (veles-gateway-configuration-gateway-enabled? configuration))
      (cons (production-service configuration #t)
            (if (veles-gateway-configuration-dev-tree configuration)
                (list (development-service configuration)) '()))
      '()))

(define (veles-gateway-shepherd-services configuration)
  (veles-gateway-validate configuration #f)
  (if (and (veles-gateway-configuration-enabled? configuration)
           (veles-gateway-configuration-gateway-enabled? configuration))
      (list (production-service configuration #f)) '()))

(define (veles-gateway-home-activation configuration)
  (with-imported-modules '((guix build utils))
    #~(begin
        (use-modules (guix build utils))
        #$(and (veles-gateway-configuration-enabled? configuration)
               (veles-gateway-configuration-vault-directory configuration)
               #~(let ((directory
                        #$(veles-gateway-configuration-vault-directory
                           configuration)))
                   (mkdir-p directory)
                   (chmod directory #o700))))))

(define (veles-gateway-activation configuration)
  (with-imported-modules '((guix build utils))
    (if (not (veles-gateway-configuration-enabled? configuration))
        #~(begin #t)
        #~(begin
            (use-modules (guix build utils))
            (let* ((pw (getpw #$(veles-gateway-configuration-user configuration)))
                   (uid (passwd:uid pw))
                   (gid (passwd:gid pw))
                   (state #$(veles-gateway-configuration-state-directory
                             configuration)))
              (mkdir-p state)
              (chown state uid gid)
              #$(and (veles-gateway-configuration-vault-directory configuration)
                     #~(let ((directory
                              #$(veles-gateway-configuration-vault-directory
                                 configuration)))
                         (mkdir-p directory)
                         (chmod directory #o700)
                         (chown directory uid gid))))))))

(define (veles-gateway-profile-packages configuration)
  (if (veles-gateway-configuration-enabled? configuration)
      (cons (veles-gateway-configuration-package configuration)
            (if (veles-gateway-configuration-age-cli? configuration)
                (list age) '()))
      '()))

(define (veles-gateway-system-profile-packages configuration)
  (append (veles-gateway-profile-packages configuration)
          ;; goonix has no firecracker or systemd-nspawn package.  Do not
          ;; name unbound packages here; those backend runtimes and their
          ;; rootfs/kernel artifacts remain explicit step-3(b) findings.
          (if (and (veles-gateway-configuration-enabled? configuration)
                   (equal? (veles-gateway-configuration-sandbox-backend configuration)
                           "firecracker"))
              (list e2fsprogs)
              '())))

(define (veles-gateway-accounts configuration)
  (if (not (veles-gateway-configuration-enabled? configuration))
      '()
      (let ((name (veles-gateway-configuration-user configuration))
            (group (configuration-group configuration)))
    (list (user-group (name group) (system? #t))
          (user-account
           (name name)
           (group group)
           (system? #t)
           (comment "Veles Agent gateway")
           (home-directory
            (veles-gateway-configuration-state-directory configuration))
           (create-home-directory? #t)
           (shell (file-append shadow "/sbin/nologin")))))))

(define (veles-gateway-etc-files configuration)
  (if (and (veles-gateway-configuration-enabled? configuration)
           (veles-gateway-configuration-install-config? configuration))
      `(("veles/config.toml"
         ,(veles-gateway-configuration-file configuration)))
      '()))

(define (veles-gateway-firewall-rules configuration)
  ;; This is an nftables snippet, not a complete firewall.  Compose it into
  ;; the system's nftables configuration; never expose the desktop API here.
  (if (and (veles-gateway-configuration-open-firewall? configuration)
           (veles-gateway-configuration-a2a? configuration))
      (string-append "tcp dport "
                     (number->string
                      (veles-gateway-configuration-a2a-port configuration))
                     " accept\n")
      ""))

(define veles-gateway-home-service-type
  (service-type
   (name 'veles-gateway-home)
   (extensions
    (list (service-extension home-shepherd-service-type
                             veles-gateway-home-shepherd-services)
          (service-extension home-activation-service-type
                             veles-gateway-home-activation)
          (service-extension home-profile-service-type
                             veles-gateway-profile-packages)))
   (description "Run the packaged and development Veles gateways.")))

(define veles-gateway-service-type
  (service-type
   (name 'veles-gateway)
   (extensions
    (list (service-extension shepherd-root-service-type
                             veles-gateway-shepherd-services)
          (service-extension activation-service-type
                             veles-gateway-activation)
          (service-extension account-service-type
                             veles-gateway-accounts)
          (service-extension profile-service-type
                             veles-gateway-system-profile-packages)
          (service-extension etc-service-type
                             veles-gateway-etc-files)))
   (description "Run the Veles Agent gateway as an unprivileged account.")))
