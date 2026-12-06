;;; Evaluation, generated-file and real user-Shepherd checks.  The supplied
;;; package is built for the flake's real check; the live service uses a
;;; small recording stand-in instead of starting that gateway.
(define-module (veles-agent service-check)
  #:use-module (guix gexp)
  #:use-module (guix packages)
  #:use-module (gnu services shepherd)
  #:use-module (gnu packages golang-crypto)
  #:use-module (gnu system shadow)
  #:use-module (veles-agent service)
  #:use-module (veles-agent service-live-check)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 match)
  #:export (veles-module-units-check
            veles-runtime-environment-check))

(define (veles-runtime-environment-check package)
  (let* ((configuration
          (veles-gateway-configuration
           (package package)
           (environment-file "/tmp/veles-module-units.env")))
         (extra-configuration
          (veles-gateway-configuration
           (inherit configuration)
           (environment '(("TEST_EXTRA" . "generated-value"))))))
    (computed-file
     "veles-runtime-environment-check"
     (with-imported-modules '((guix build utils))
       #~(begin
         (use-modules (guix build utils) (ice-9 rdelim) (srfi srfi-1))
         (define scratch (mkdtemp "/tmp/veles-environment-check-XXXXXX"))
         (define environment-file (string-append scratch "/service.env"))
         (define (evaluate-environment)
           (let ((expression
                  (let replace ((form '#$(gexp->approximate-sexp
                                          (veles-gateway-runtime-environment
                                           configuration #t))))
                    (cond ((equal? form "/tmp/veles-module-units.env")
                           environment-file)
                          ((pair? form) (cons (replace (car form))
                                              (replace (cdr form))))
                          (else form)))))
             (primitive-eval expression)))
         (call-with-output-file environment-file
           (lambda (port)
             (display
              "# comment\n; comment\nexport LANG=en_US.UTF-8\n TEST_SPACED = spaced value \nTEST_QUOTED=\"value with spaces\"\nTEST_EMPTY=\nTEST_INHERITED=from-file\nTEST_INHERITED=last-value\n"
              port)))
         (setenv "TEST_INHERITED" "from-parent")
         (setenv "TEST_UNRELATED" "from-parent")
         (setenv "TEST_QUOTED" "from-parent")
         (define (count-name environment name)
           (count (lambda (entry) (string-prefix? name entry)) environment))
         (let ((environment (evaluate-environment)))
           (unless (member "TEST_QUOTED=value with spaces" environment)
             (error "quotes were not removed"))
           (unless (member "TEST_EMPTY=" environment)
             (error "empty value lost"))
           (unless (member "TEST_SPACED=spaced value" environment)
             (error "whitespace around environment assignment not trimmed"
                    environment))
           (unless (member "TEST_INHERITED=last-value" environment)
             (error "environment file did not override inherited value"
                    environment))
           (unless (= 1 (count-name environment "TEST_INHERITED="))
             (error "duplicate environment name was not collapsed"
                    environment))
           (when (any (lambda (entry) (string-prefix? ";" entry)) environment)
             (error "semicolon comment became a variable" environment))
           (unless (member "TEST_UNRELATED=from-parent" environment)
             (error "unrelated inherited variable was dropped"))
           (unless (and (= 1 (count-name environment "LANG="))
                        (= 1 (count-name environment "LC_ALL="))
                        (= 1 (count-name environment "TEST_QUOTED="))
                        (member "LANG=en_US.UTF-8" environment)
                        (not (member "TEST_QUOTED=from-parent" environment)))
             (error "environment precedence or uniqueness is wrong"
                    environment)))
         ;; The second evaluation must see the file's value, not a value
         ;; planted by this check itself.
         (let ((environment (evaluate-environment)))
           (unless (and (= 1 (count-name environment "TEST_INHERITED="))
                        (member "TEST_INHERITED=last-value" environment))
             (error "inherited value did not yield to environment file"
                    environment)))
         (delete-file environment-file)
         (let ((accepted?
                (catch #t
                  (lambda ()
                    (evaluate-environment)
                    #t)
                  (lambda args
                    (format #t "missing environment file rejected: ~s~%" args)
                    #f))))
           (when accepted?
             (error "missing environment file was accepted")))
         ;; A generated variable is below the file layer, not above it.
         (call-with-output-file environment-file
           (lambda (port) (display "TEST_EXTRA=file-value\n" port)))
         (let ((expression
                (let replace ((form '#$(gexp->approximate-sexp
                                        (veles-gateway-runtime-environment
                                         extra-configuration #t))))
                   (cond ((equal? form "/tmp/veles-module-units.env")
                          environment-file)
                         ((pair? form) (cons (replace (car form))
                                             (replace (cdr form))))
                         (else form)))))
           (unless (member "TEST_EXTRA=file-value" (primitive-eval expression))
             (error "file did not override generated extra environment")))
         (call-with-output-file #$output
           (lambda (port) (display "environment checks passed\n" port))))))))

(define (veles-module-units-check package)
  (define* (configuration #:key (dev-tree #f) (dev-profile "debug")
                         (dev-auto-start? #f) (vault-directory #f)
                         (gateway-enabled? #t) (desktop-api? #f)
                         (sandbox-backend "native") (sandbox-network #t)
                         (sandbox-image #f) (sandbox-kernel #f)
                         (sandbox-mounts '())
                         (settings #f) (install-config? #f))
    (veles-gateway-configuration
     (package package)
     (dev-tree dev-tree)
     (dev-profile dev-profile)
     (dev-auto-start? dev-auto-start?)
     (vault-directory vault-directory)
     (gateway-enabled? gateway-enabled?)
     (desktop-api? desktop-api?)
     (sandbox-backend sandbox-backend)
     (sandbox-network sandbox-network)
     (sandbox-image sandbox-image)
     (sandbox-kernel sandbox-kernel)
     (sandbox-mounts sandbox-mounts)
     (settings settings)
     (install-config? install-config?)))
  (define (service-named config name)
    (find (lambda (service)
            (equal? (shepherd-service-provision service) (list name)))
          (veles-gateway-home-shepherd-services config)))
  (define (service-file config name)
    (shepherd-service-file (service-named config name)))
  (define with-tree (configuration #:dev-tree "veles-agent"))
  (define no-tree (configuration))
  (define laptop (configuration #:dev-tree "veles-agent"
                                #:dev-auto-start? #t))
  (define vault (configuration #:dev-tree "veles-agent"
                               #:vault-directory "/persist/veles/vault"))
  (define system-config
    (configuration #:settings "[model]\ndefault = \"test\"\n"))
  (define native-config
    (configuration #:settings "[model]\ndefault = \"test\""))
  (define podman-config
    (configuration #:settings "[model]\ndefault = \"test\"\n"
                   #:sandbox-backend "podman"))
  (define nspawn-config
    (configuration #:sandbox-backend "nspawn"
                   #:sandbox-image "/srv/nspawn-root"))
  (define firecracker-config
    (configuration #:sandbox-backend "firecracker"
                   #:sandbox-network #f
                   #:sandbox-image "/srv/root.img"
                   #:sandbox-kernel "/srv/vmlinux"))
  (define file-settings-config
    (configuration
     #:settings (plain-file "veles-settings.toml"
                            "[model]\ndefault = \"from-file\"\n")))
  (define mounts-config
    (configuration #:sandbox-mounts '(("/host" "/guest" "ro"))))
  (define (reject thunk expected)
    (let ((thrown? #t))
      (catch #t
        (lambda () (thunk) (set! thrown? #f))
        (lambda (key . args)
          (let ((message (with-output-to-string
                          (lambda () (write (cons key args))))))
            (unless (string-contains message expected)
              (error "wrong configuration error" message expected)))))
      (unless thrown?
        (error "configuration was accepted" expected))))
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:sandbox-backend "firecracker")))
          "firecracker has no networking")
  (reject (lambda ()
            (veles-gateway-validate
             (veles-gateway-configuration
              (package package)
              (sandbox-backend "firecracker")
              (sandbox-network #f)
              (sandbox-mounts '(("/host" "/guest" "ro")))) #t))
          "firecracker cannot mount host paths")
  (reject (lambda () (veles-gateway-shepherd-services (configuration)))
          "system gateway needs settings or an environment file")
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:install-config? #t)))
          "install-config is system only")
  (reject (lambda ()
            (veles-gateway-shepherd-services
             (configuration #:dev-tree "tree"
                            #:settings "[model]\ndefault = \"test\"\n")))
          "dev gateway is a home service")
  (reject (lambda ()
            (veles-gateway-configuration-file
             (configuration #:settings "[sandbox]\nbackend = \"native\"\n"
                            #:sandbox-backend "native")))
          "settings must not contain [sandbox]")
  (let ((disabled-invalid
         (veles-gateway-configuration
          (package package) (enabled? #f)
          (dev-profile "not-a-profile"))))
    (veles-gateway-home-shepherd-services disabled-invalid)
    (veles-gateway-shepherd-services disabled-invalid))
  ;; gateway-enabled? #f still installs the package and its sandbox config.
  ;; The three Nix assertions therefore apply even with no gateway unit.
  (reject (lambda ()
            (veles-gateway-shepherd-services
             (configuration #:gateway-enabled? #f
                            #:settings "[model]\ndefault = \"test\"\n"
                            #:sandbox-backend "firecracker")))
          "firecracker has no networking")
  (reject (lambda ()
            (veles-gateway-shepherd-services
             (configuration #:gateway-enabled? #f
                            #:settings "[model]\ndefault = \"test\"\n"
                            #:sandbox-backend "firecracker"
                            #:sandbox-network #f
                            #:sandbox-image "/tmp/rootfs.img"
                            #:sandbox-kernel "/tmp/vmlinux"
                            #:sandbox-mounts '(("/host" "/guest" "ro")))))
          "firecracker cannot mount host paths")
  (reject (lambda ()
            (veles-gateway-shepherd-services
             (configuration #:gateway-enabled? #f)))
          "system gateway needs settings or an environment file")
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:sandbox-backend "nspawn")))
          "nspawn rootfs image")
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:sandbox-backend "firecracker"
                            #:sandbox-network #f)))
          "firecracker rootfs image")
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:sandbox-backend "firecracker"
                            #:sandbox-network #f
                            #:sandbox-image "/tmp/rootfs.img")))
          "firecracker guest kernel")
  (reject (lambda ()
            (veles-gateway-home-shepherd-services
             (configuration #:gateway-enabled? #f #:desktop-api? #t)))
          "desktop/A2A environment needs an enabled gateway")
  (unless (and (service-named with-tree 'veles-gateway)
               (service-named with-tree 'veles-gateway-dev))
    (error "production and dev services must both be installed"))
  (unless (not (shepherd-service-auto-start?
                (service-named with-tree 'veles-gateway)))
    (error "production must not auto-start"))
  (unless (and (not (shepherd-service-auto-start?
                     (service-named with-tree 'veles-gateway-dev)))
               (shepherd-service-auto-start?
                (service-named laptop 'veles-gateway-dev)))
    (error "dev auto-start must be explicit"))
  (when (service-named no-tree 'veles-gateway-dev)
    (error "no dev tree must mean no dev service"))
  (unless (member "VELES_VAULT_DIR=/persist/veles/vault"
                  (veles-gateway-configuration-environment vault #t))
    (error "vault must reach both services"))
  (when (any (lambda (entry) (string-prefix? "VELES_VAULT_DIR=" entry))
             (veles-gateway-configuration-environment no-tree #t))
    (error "default vault must not set VELES_VAULT_DIR"))
  (unless (equal? (list package age)
                  (veles-gateway-profile-packages no-tree))
    (error "profile must contain the configured package and age"))
  (let ((accounts (veles-gateway-accounts system-config)))
    (unless (and (= 2 (length accounts))
                 (equal? "veles" (user-account-name (cadr accounts)))
                 (equal? "veles" (user-group-name (car accounts)))
                 (equal? "veles" (user-account-group (cadr accounts))))
      (error "system account or group identity is wrong")))
  (let ((environment
         (veles-gateway-configuration-environment system-config #f)))
    (for-each (lambda (entry)
                (unless (member entry environment)
                  (error "system environment missing" entry)))
              '("HOME=/var/lib/veles" "USER=veles" "LOGNAME=veles"
                "VELES_HOME=/var/lib/veles")))
  (unless (shepherd-service-auto-start?
           (service-named
            (veles-gateway-configuration
             (inherit no-tree) (auto-start? #t))
            'veles-gateway))
    (error "production auto-start field was ignored"))
  (let ((disabled
         (veles-gateway-configuration
          (package package) (enabled? #f)
          (vault-directory "/persist/veles/vault")
          (install-config? #t))))
    (unless (null? (veles-gateway-home-shepherd-services disabled))
      (error "disabled home service installed a Shepherd service"))
    (unless (null? (veles-gateway-shepherd-services disabled))
      (error "disabled system service installed a Shepherd service"))
    (unless (null? (veles-gateway-profile-packages disabled))
      (error "disabled home service installed profile packages"))
    (unless (null? (veles-gateway-system-profile-packages disabled))
      (error "disabled system service installed profile packages"))
    (unless (null? (veles-gateway-accounts disabled))
      (error "disabled service installed an account"))
    (unless (null? (veles-gateway-etc-files disabled))
      (error "disabled service installed /etc config"))
    (unless (equal? '(begin #t)
                    (gexp->approximate-sexp
                     (veles-gateway-activation disabled)))
      (error "disabled system service installed activation"))
    (when (string-contains
           (with-output-to-string
            (lambda ()
              (write (gexp->approximate-sexp
                      (veles-gateway-home-activation disabled)))))
           "/persist/veles/vault")
      (error "disabled home service installed vault activation")))
  (reject (lambda ()
            (veles-gateway-validate
             (veles-gateway-configuration
              (package package)
              (sandbox-mounts '(("relative" "/guest" "rw")))) #t))
          "sandbox mount needs absolute paths")
  (veles-gateway-validate
   (veles-gateway-configuration
    (package package)
    (sandbox-mounts '(("/host" "/guest" "ro")))) #t)
  (let ((firewall
         (veles-gateway-firewall-rules
          (veles-gateway-configuration
           (package package) (open-firewall? #t) (a2a? #t)
           (a2a-port 9900) (desktop-api? #t) (desktop-port 8642)))))
    (unless (and (string-contains firewall "9900")
                 (not (string-contains firewall "8642")))
      (error "firewall opens A2A only")))
  (computed-file
   "veles-module-units"
   (with-imported-modules '((guix build utils))
     #~(begin
         (use-modules (guix build utils) (ice-9 textual-ports))
         (define (read file) (call-with-input-file file get-string-all))
         (define (exact file expected)
           (let ((actual (read file)))
             (unless (string=? actual expected)
               (error "generated TOML differs" actual expected))))
         (define (contains file text)
           (unless (string-contains (read file) text)
             (error "generated file lacks expected text" file text)))
         (exact #$(veles-gateway-configuration-file native-config)
                "[model]\ndefault = \"test\"\n[sandbox]\nbackend = \"native\"\nimage = \"veles-sandbox:latest\"\nnetwork = true\ncapabilities = \"drop\"\nmemory_mb = 256\nmounts = []\nextra_args = []\n")
         (exact #$(veles-gateway-configuration-file podman-config)
                "[model]\ndefault = \"test\"\n[sandbox]\nbackend = \"podman\"\nimage = \"veles-sandbox:latest\"\nnetwork = true\ncapabilities = \"drop\"\nmemory_mb = 256\nmounts = []\nextra_args = []\n")
         (exact #$(veles-gateway-configuration-file nspawn-config)
                "[sandbox]\nbackend = \"nspawn\"\nimage = \"/srv/nspawn-root\"\nnetwork = true\ncapabilities = \"drop\"\nmemory_mb = 256\nmounts = []\nextra_args = []\n")
         (exact #$(veles-gateway-configuration-file firecracker-config)
                "[sandbox]\nbackend = \"firecracker\"\nimage = \"/srv/root.img\"\nnetwork = false\ncapabilities = \"drop\"\nmemory_mb = 256\nmounts = []\nextra_args = []\nkernel_path = \"/srv/vmlinux\"\n")
         (exact #$(veles-gateway-configuration-file file-settings-config)
                "[model]\ndefault = \"from-file\"\n[sandbox]\nbackend = \"native\"\nimage = \"veles-sandbox:latest\"\nnetwork = true\ncapabilities = \"drop\"\nmemory_mb = 256\nmounts = []\nextra_args = []\n")
         (exact #$(veles-gateway-configuration-file mounts-config)
                "[sandbox]\nbackend = \"native\"\nimage = \"veles-sandbox:latest\"\nnetwork = true\ncapabilities = \"drop\"\nmemory_mb = 256\n[[sandbox.mounts]]\ncontainer = \"/guest\"\nhost = \"/host\"\nmode = \"ro\"\nextra_args = []\n")
         (contains #$(service-file with-tree 'veles-gateway)
                   (string-append #$package "/bin/veles"))
         (contains #$(service-file with-tree 'veles-gateway)
                   "make-kill-destructor SIGTERM #:grace-period 30")
         (contains #$(service-file vault 'veles-gateway)
                   "VELES_VAULT_DIR=/persist/veles/vault")
         (contains #$(service-file vault 'veles-gateway-dev)
                   "VELES_VAULT_DIR=/persist/veles/vault")
         (contains #$(shepherd-service-file
                      (car (veles-gateway-shepherd-services system-config)))
                   "VELES_HOME=/var/lib/veles")
         (read #$(veles-runtime-environment-check package))
         (read #$(veles-service-live-check))
         (invoke #$(program-file
                    "veles-vault-activation-check"
                    (with-imported-modules '((guix build utils))
                      #~(begin
                          (use-modules (guix build utils) (ice-9 match))
                          (let* ((directory
                                  (string-append "/tmp/veles-vault-activation-"
                                                 (number->string (getpid))))
                                 ;; Substitute only the fixture path in the
                                 ;; real activation expression.  No system
                                 ;; vault or live service is touched.
                                 (expression
                                  (let replace ((form
                                                 '#$(gexp->approximate-sexp
                                                     (veles-gateway-home-activation
                                                      vault))))
                                    (match form
                                      ("/persist/veles/vault" directory)
                                      ((head . tail)
                                       (cons (replace head) (replace tail)))
                                      (_ form)))))
                            (primitive-eval
                             `(begin
                                (use-modules (guix build utils))
                                ,expression))
                            (unless (= #o700 (logand (stat:mode (stat directory))
                                                     #o777))
                              (error "vault activation mode is not 0700"))
                            (delete-file-recursively directory))))))
         (contains #$(program-file "veles-home-activation-check"
                                   (veles-gateway-home-activation vault))
                   "/persist/veles/vault")
         (contains #$(program-file "veles-home-activation-mode-check"
                                   (veles-gateway-home-activation vault))
                   "chmod directory 448")
         (contains #$(program-file "veles-system-activation-check"
                                   (veles-gateway-activation system-config))
                   "/var/lib/veles")
         (contains #$(veles-gateway-configuration-file system-config)
                   "[model]")
         (contains #$(veles-gateway-configuration-file system-config)
                   "backend = \"native\"")
         (contains #$(cadr (car (veles-gateway-etc-files
                                (configuration
                                 #:settings "[model]\ndefault = \"test\"\n"
                                 #:install-config? #t))))
                   "[model]")
         (call-with-output-file #$output
           (lambda (port)
             (display "module-units: all assertions passed\n" port)))))))
