;;; Pure Docker/OCI metadata rewriting, shared by probes and the image builder.
(define-module (veles-agent oci-config)
  #:use-module (srfi srfi-1)
  #:export (oci-config))

(define (without keys fields)
  (filter (lambda (field) (not (member (car field) keys))) fields))

(define (oci-config base environment command labels port home image profile)
  "Replace pack's runtime metadata, preserving its other image fields.
ENVIRONMENT is an alist.  JSON arrays use vectors and JSON objects use
association lists, as in guile-json's decoded representation."
  (let* ((runtime (assoc-ref base "config"))
         (profile-env (or (assoc-ref runtime "env") '()))
         (profile-env (if (vector? profile-env)
                          (vector->list profile-env) profile-env))
         ;; The deployment supplies the certificate variables below.  Keep
         ;; pack's other profile entries (PATH, CURL_CA_BUNDLE), not its
         ;; duplicate certificate values.
         (profile-env
          (filter (lambda (entry)
                    (not (or (string-prefix? "SSL_CERT_FILE=" entry)
                             (string-prefix? "SSL_CERT_DIR=" entry))))
                  profile-env))
         (environment
          (append
           (map (lambda (pair)
                  (string-append (car pair) "=" (cdr pair))) environment)
           (list
            (string-append "SSL_CERT_FILE=" profile
                           "/etc/ssl/certs/ca-bundle.crt")
            (string-append "SSL_CERT_DIR=" profile "/etc/ssl/certs"))
           profile-env))
         (volumes (assoc-ref runtime "volumes"))
         (volumes (if (vector? volumes) (vector->list volumes) volumes)))
    (append
     (without '("config") base)
     `(("config"
        . ,(append
            `(("User" . "1000:1000")
              ("WorkingDir" . ,home)
              ("Cmd" . ,(list->vector command))
              ("Labels" . ,labels)
              ("ExposedPorts" . ((,(string->symbol port) . ())))
              ("Entrypoint" . #(,(string-append image "/bin/veles")))
              ("Env" . ,(list->vector (delete-duplicates environment))))
            (if (pair? volumes)
                `(("Volumes"
                   . ,(map (lambda (entry)
                             (cons (string->symbol (car entry)) '()))
                           volumes)))
                '())
            (without
             '("env" "entrypoint" "volumes" "Volumes"
               "User" "WorkingDir" "Cmd" "Labels"
               "ExposedPorts" "Entrypoint" "Env")
             runtime)))))))
