;;; A real user-Shepherd exercise of generated service files.  The scratch
;;; root is private to the build; no live gateway, provider, fixed /tmp
;;; fixture, or existing Shepherd is touched.
(define-module (veles-agent service-live-check)
  #:use-module (guix gexp)
  #:use-module (gnu packages admin)
  #:use-module (gnu packages guile)
  #:use-module (gnu packages guile-xyz)
  #:use-module (gnu services shepherd)
  #:use-module (veles-agent service)
  #:use-module (srfi srfi-1)
  #:export (veles-service-live-check))

(define (veles-service-live-check)
  (let* ((stand-in
          (program-file
           "veles-service-stand-in"
           #~(begin
               (call-with-output-file (getenv "VELES_TEST_RECORD")
                 (lambda (port)
                   (format port "executable=~a\n" (car (command-line)))
                   (format port "argv=~a\n"
                           (string-join (cdr (command-line)) " "))
                   (format port "cwd=~a\n" (getcwd))
                   (for-each (lambda (entry) (format port "~a\n" entry))
                             (environ))))
               (sleep 300))
           #:guile guile-3.0))
         (package
          (computed-file
           "veles-service-stand-in-package"
           (with-imported-modules '((guix build utils))
             #~(begin
                 (use-modules (guix build utils))
                 (mkdir-p (string-append #$output "/bin"))
                 (symlink #$stand-in
                          (string-append #$output "/bin/veles"))))))
         (configuration
          (veles-gateway-configuration
           (package package)
           (desktop-api? #t) (desktop-host "127.0.0.1")
           (desktop-port 18742) (a2a? #t) (a2a-port 19900)
           (vault-directory "/tmp/veles-live-vault")
           (environment '(("VELES_TEST_GENERATED" . "from-config")))
           (dev-tree "relative-tree")
           (environment-file "/tmp/veles-live.env")))
         (absolute-configuration
          (veles-gateway-configuration
           (package package)
           (dev-tree "/tmp/veles-live-absolute")
           (environment-file "/tmp/veles-live.env")))
         (production-and-relative
          (map (lambda (service)
                 (shepherd-service (inherit service) (auto-start? #f)))
               (veles-gateway-home-shepherd-services configuration)))
         (absolute
          (shepherd-service
           (inherit (cadr (veles-gateway-home-shepherd-services
                           absolute-configuration)))
           (provision '(veles-gateway-dev-absolute))
           (auto-start? #f)))
         (services (append production-and-relative (list absolute)))
         (service-files
          (computed-file
           "veles-live-service-files"
           #~(begin
               (mkdir #$output)
               (for-each
                (lambda (source name)
                  (copy-file source (string-append #$output "/" name)))
                '#$(map shepherd-service-file services)
                '("production.scm" "relative.scm" "absolute.scm")))))
         (config
          (computed-file
           "veles-live-shepherd.conf"
           #~(call-with-output-file #$output
               (lambda (port)
                 (display "(use-modules (shepherd service))\n" port)
                 (display "(register-services\n" port)
                 (for-each (lambda (file)
                             (format port "  (load ~s)\n"
                                     (string-append #$service-files "/" file)))
                           '("production.scm" "relative.scm" "absolute.scm"))
                 (display ")\n" port))))))
    (computed-file
     "veles-service-live-check"
     (with-extensions (list shepherd-1.0 guile-fibers-1.4)
       (with-imported-modules '((guix build utils))
         #~(begin
             (use-modules (guix build utils) (ice-9 textual-ports)
                          (ice-9 popen) (rnrs base) (srfi srfi-1))
             (define root (mkdtemp (string-append (or (getenv "TMPDIR") "/tmp")
                                                  "/veles-live-XXXXXX")))
             (define home (string-append root "/home"))
             (define runtime (string-append root "/runtime"))
             (define socket (string-append runtime "/shepherd/socket"))
             (define log (string-append root "/shepherd.log"))
             (define record (string-append root "/record"))
             (define environment-file (string-append root "/service.env"))
             (define config-copy (string-append root "/shepherd.conf"))
             (define service-copy (string-append root "/services"))
             (define absolute-tree (string-append root "/absolute-tree"))
             (define herd #$(file-append shepherd-1.0 "/bin/herd"))
             (define shepherd #$(file-append shepherd-1.0 "/bin/shepherd"))
             (define shepherd-pid #f)
             (define (read file) (call-with-input-file file get-string-all))
             (define (read-herd . arguments)
               (let* ((error-file (string-append root "/herd-error"))
                      (port (parameterize ((current-error-port
                                            (open-output-file error-file)))
                              (apply open-pipe* OPEN_BOTH herd "-s" socket
                                     arguments)))
                      (text (get-string-all port))
                      (status (status:exit-val (close-pipe port)))
                      (error-text (if (file-exists? error-file)
                                      (read error-file) ""))
                      (combined (string-append text error-text)))
                 (format #t "herd ~a => ~s\n~a" arguments status combined)
                 (values combined status)))
             (define (herd-ok . arguments)
               (let-values (((text status) (apply read-herd arguments)))
                 (unless (zero? status)
                   (error "herd command failed" arguments text))))
             (define (wait-for predicate description)
               (let loop ((remaining 200))
                 (cond ((predicate) #t)
                       ((zero? remaining)
                        (error "timed out" description
                               (if (file-exists? log) (read log) "no log")))
                       (else (usleep 100000) (loop (- remaining 1))))))
             (define (expect-stopped name)
               (let-values (((text status) (read-herd "status" name)))
                 (unless (and (zero? status) (string-contains text "stopped"))
                   (error "service is not stopped" name text))))
             (define (expect-running name)
               (let-values (((text status) (read-herd "status" name)))
                 (unless (and (zero? status) (string-contains text "running"))
                   (error "service is not running" name text))
                 (let ((start (string-contains text "Main PID: ")))
                   (unless start (error "running service has no PID" text))
                   (let* ((rest (substring text (+ start 10)))
                          (end (string-index rest #\newline)))
                     (string->number (string-take rest end))))))
             (define (stop-if-running name)
               (let-values (((text status) (read-herd "status" name)))
                 (when (and (zero? status) (string-contains text "running"))
                   (false-if-exception (herd-ok "stop" name)))))
             (define (binary tree)
               (string-append tree "/target/debug/veles"))
             (define (install-binary tree)
               (mkdir-p (dirname (binary tree)))
               (copy-file #$(file-append package "/bin/veles") (binary tree))
               (chmod (binary tree) #o755))
             (define (clear-record)
               (when (file-exists? record) (delete-file record)))
             (define (wait-record)
               (wait-for (lambda () (file-exists? record)) "recorded start")
               (read record))
             (define (expect-recording expected)
               (let ((text (wait-record)))
                 (for-each (lambda (value)
                             (unless (string-contains text value)
                               (error "recorded observation lacks" value text)))
                           expected)))
             (define (expect-start-failure name required-text)
               (let-values (((text status) (read-herd "start" name)))
                 (when (zero? status)
                   (error "start unexpectedly succeeded" name text))
                 (unless (or (string-contains text required-text)
                             (and (file-exists? log)
                                  (string-contains (read log) required-text)))
                   (error "start failure lacks diagnostic" required-text text
                          (if (file-exists? log) (read log) "no log"))))
               (expect-stopped name)
               (herd-ok "status" "root"))
             (mkdir-p home)
             (mkdir-p runtime)
             (chmod runtime #o700)
             (setenv "HOME" home)
             (setenv "XDG_RUNTIME_DIR" runtime)
             (setenv "XDG_STATE_HOME" (string-append home "/.local/state"))
             (setenv "VELES_TEST_RECORD" record)
             (setenv "TEST_INHERITED" "inherited")
             (setenv "LANG" "inherited-LANG")
             (call-with-output-file environment-file
               (lambda (port)
                 (display "LANG=from-file\nTEST_INHERITED=from-file\nTEST_QUOTED=\"value with spaces\"\n" port)))
             (copy-file #$config config-copy)
             (copy-recursively #$service-files service-copy)
             (for-each
              (lambda (file)
                (substitute* file
                  (("/tmp/veles-live.env") environment-file)
                  (("/tmp/veles-live-vault") (string-append root "/vault"))
                  (("/tmp/veles-live-absolute") absolute-tree)))
              (find-files service-copy "\\.scm$"))
             (substitute* config-copy
               ((#$service-files) service-copy))
             (dynamic-wind
               (lambda ()
                 (set! shepherd-pid (primitive-fork))
                 (when (zero? shepherd-pid)
                   (redirect-port (open-file log "a0") (current-output-port))
                   (redirect-port (open-file log "a0") (current-error-port))
                   (execl shepherd shepherd "--config" config-copy
                          "--socket" socket)))
               (lambda ()
                 (wait-for (lambda () (file-exists? socket)) "Shepherd socket")
                 (herd-ok "start" "veles-gateway")
                 (expect-recording
                  (list (string-append "executable="
                                       #$package "/bin/veles")
                        "argv=gateway run" "LANG=from-file"
                        "LC_ALL=C.UTF-8" "VELES_DESKTOP_HOST=127.0.0.1"
                        "VELES_DESKTOP_PORT=18742" "A2A_PORT=19900"
                        "VELES_TEST_GENERATED=from-config"
                        (string-append "VELES_VAULT_DIR=" root "/vault")
                        "TEST_INHERITED=from-file"
                        "TEST_QUOTED=value with spaces"
                        (string-append "cwd=" home "\n")))
                 (let ((text (read record)))
                   (for-each
                    (lambda (name)
                      (unless (= 1 (length (filter (lambda (line)
                                                    (string-prefix?
                                                     (string-append name "=")
                                                     line))
                                                  (string-split text #\newline))))
                        (error "duplicate environment name" name text)))
                    '("LANG" "LC_ALL" "TEST_INHERITED" "TEST_QUOTED")))
                 (expect-running "veles-gateway")
                 (let ((pid (expect-running "veles-gateway")))
                   (herd-ok "stop" "veles-gateway")
                   (expect-stopped "veles-gateway")
                   (wait-for (lambda () (catch 'system-error
                                          (lambda () (kill pid 0) #f)
                                          (const #t)))
                             "production process gone"))
                 (delete-file environment-file)
                 (expect-start-failure "veles-gateway" environment-file)
                 (call-with-output-file environment-file
                   (lambda (port) (display "LANG=from-file\n" port)))
                 (install-binary (string-append home "/relative-tree"))
                 (clear-record)
                 (herd-ok "start" "veles-gateway-dev")
                 (expect-recording
                  (list (string-append "executable="
                                       (binary (string-append
                                                home "/relative-tree")))))
                 (expect-running "veles-gateway-dev")
                 (herd-ok "stop" "veles-gateway-dev")
                 (install-binary absolute-tree)
                 (clear-record)
                 (herd-ok "start" "veles-gateway-dev-absolute")
                 (expect-recording
                  (list (string-append "executable=" (binary absolute-tree))))
                 (expect-running "veles-gateway-dev-absolute")
                 (herd-ok "stop" "veles-gateway-dev-absolute")
                 (delete-file-recursively absolute-tree)
                 (expect-start-failure "veles-gateway-dev-absolute"
                                       (binary absolute-tree))
                 (expect-start-failure "veles-gateway-dev-absolute"
                                       "cargo build")
                 (herd-ok "status" "root")
                 (call-with-output-file #$output
                   (lambda (port)
                     (display "live Shepherd checks passed\n" port))))
               (lambda ()
                 (when shepherd-pid
                   (for-each stop-if-running
                             '("veles-gateway" "veles-gateway-dev"
                               "veles-gateway-dev-absolute"))
                   (false-if-exception (kill shepherd-pid SIGTERM))
                   (false-if-exception (waitpid shepherd-pid)))))))))))
