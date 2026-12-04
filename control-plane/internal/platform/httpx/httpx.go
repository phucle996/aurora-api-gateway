package httpx

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
)

const MaxBodyBytes = 4 << 20

type ErrorKind int

const (
	KindValidation ErrorKind = iota + 1
	KindUnauthorized
	KindForbidden
	KindNotFound
	KindConflict
	KindPreconditionFailed
	KindTooManyRequests
	KindBadGateway
	KindInternal
)

type APIError struct {
	Kind    ErrorKind
	Code    string
	Message string
	Details any
}

func (e *APIError) Error() string {
	return e.Message
}

func Validation(code, msg string) error {
	return &APIError{Kind: KindValidation, Code: code, Message: msg}
}

func Unauthorized(code, msg string) error {
	return &APIError{Kind: KindUnauthorized, Code: code, Message: msg}
}

func Forbidden(code, msg string) error {
	return &APIError{Kind: KindForbidden, Code: code, Message: msg}
}

func NotFound(code, msg string) error {
	return &APIError{Kind: KindNotFound, Code: code, Message: msg}
}

func Conflict(code, msg string, details any) error {
	return &APIError{Kind: KindConflict, Code: code, Message: msg, Details: details}
}

func PreconditionFailed(code, msg string) error {
	return &APIError{Kind: KindPreconditionFailed, Code: code, Message: msg}
}

func TooManyRequests(code, msg string) error {
	return &APIError{Kind: KindTooManyRequests, Code: code, Message: msg}
}

func BadGateway(code, msg string) error {
	return &APIError{Kind: KindBadGateway, Code: code, Message: msg}
}

func Internal(msg string, err error) error {
	if err != nil {
		return &APIError{Kind: KindInternal, Code: "internal_error", Message: fmt.Sprintf("%s: %v", msg, err)}
	}
	return &APIError{Kind: KindInternal, Code: "internal_error", Message: msg}
}

func WriteError(c *gin.Context, err error) {
	var ae *APIError
	if errors.As(err, &ae) {
		status := http.StatusInternalServerError
		switch ae.Kind {
		case KindValidation:
			status = http.StatusBadRequest
		case KindUnauthorized:
			status = http.StatusUnauthorized
		case KindForbidden:
			status = http.StatusForbidden
		case KindNotFound:
			status = http.StatusNotFound
		case KindConflict:
			status = http.StatusConflict
		case KindPreconditionFailed:
			status = http.StatusPreconditionFailed
		case KindTooManyRequests:
			status = http.StatusTooManyRequests
		case KindBadGateway:
			status = http.StatusBadGateway
		}
		payload := gin.H{
			"error":   ae.Code,
			"message": ae.Message,
		}
		if ae.Details != nil {
			payload["details"] = ae.Details
		}
		c.JSON(status, payload)
		return
	}
	c.JSON(http.StatusInternalServerError, gin.H{
		"error":   "internal_error",
		"message": err.Error(),
	})
}

func BindJSON(c *gin.Context, dst any) error {
	limited := io.LimitReader(c.Request.Body, MaxBodyBytes+1)
	raw, err := io.ReadAll(limited)
	if err != nil {
		return Validation("invalid_body", "failed to read request body")
	}
	if len(raw) > MaxBodyBytes {
		return Validation("body_too_large", "request body exceeds 4 MiB limit")
	}
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(dst); err != nil {
		return Validation("invalid_json", fmt.Sprintf("invalid JSON payload: %v", err))
	}
	if err := dec.Decode(&struct{}{}); err != io.EOF {
		return Validation("invalid_json", "unexpected trailing tokens in JSON payload")
	}
	return nil
}

func ValidateSlugID(id string) error {
	if id == "" || len(id) > 64 {
		return Validation("invalid_id", "id must be 1..64 characters matching ^[a-z0-9][a-z0-9._-]{0,63}$")
	}
	if !isSlugStart(id[0]) {
		return Validation("invalid_id", fmt.Sprintf("id %q must start with lowercase letter or digit", id))
	}
	for i := 1; i < len(id); i++ {
		if !isSlugChar(id[i]) {
			return Validation("invalid_id", fmt.Sprintf("id %q contains invalid character %q", id, id[i]))
		}
	}
	return nil
}

func ValidateNginxToken(field, val string) error {
	if val == "" || len(val) > 128 {
		return Validation("invalid_token", fmt.Sprintf("%s must be 1..128 characters", field))
	}
	for i := 0; i < len(val); i++ {
		b := val[i]
		if !((b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '_' || b == '-' || b == '.' || b == ':') {
			return Validation("invalid_token", fmt.Sprintf("%s contains disallowed character %q", field, b))
		}
	}
	return nil
}

func NewID(prefix string) string {
	var buf [6]byte
	_, _ = rand.Read(buf[:])
	return prefix + "_" + hex.EncodeToString(buf[:])
}

func RequestID() gin.HandlerFunc {
	return func(c *gin.Context) {
		rid := strings.TrimSpace(c.GetHeader("X-Request-ID"))
		if rid == "" || len(rid) > 128 {
			var buf [8]byte
			_, _ = rand.Read(buf[:])
			rid = hex.EncodeToString(buf[:])
		}
		c.Header("X-Request-ID", rid)
		c.Set("request_id", rid)
		c.Next()
	}
}

func AccessLogger() gin.HandlerFunc {
	return func(c *gin.Context) {
		start := time.Now()
		c.Next()
		log.Printf("[HTTP] %s %s -> %d (%s)", c.Request.Method, c.Request.URL.Path, c.Writer.Status(), time.Since(start).Round(time.Microsecond))
	}
}

func SetVersionETag(c *gin.Context, version int64) {
	c.Header("ETag", `"`+strconv.FormatInt(version, 10)+`"`)
}

func ParseIfMatchVersion(c *gin.Context) (*int64, error) {
	raw := strings.TrimSpace(c.GetHeader("If-Match"))
	if raw == "" {
		return nil, nil
	}
	raw = strings.TrimPrefix(raw, "W/")
	raw = strings.TrimPrefix(raw, "w/")
	raw = strings.Trim(strings.TrimSpace(raw), `"`)
	v, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || v < 1 {
		return nil, Validation("invalid_if_match", "If-Match header must be a positive integer version")
	}
	return &v, nil
}

type PageQuery struct {
	Limit      int
	Offset     int
	EnabledInt int // -1 = all, 0 = false, 1 = true
}

func ParsePageQuery(c *gin.Context) (PageQuery, error) {
	q := PageQuery{Limit: 100, Offset: 0, EnabledInt: -1}
	if raw := strings.TrimSpace(c.Query("limit")); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 1 || n > 500 {
			return PageQuery{}, Validation("invalid_limit", "limit must be an integer between 1 and 500")
		}
		q.Limit = n
	}
	if raw := strings.TrimSpace(c.Query("offset")); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 0 {
			return PageQuery{}, Validation("invalid_offset", "offset must be a non-negative integer")
		}
		q.Offset = n
	}
	if raw := strings.TrimSpace(c.Query("enabled")); raw != "" {
		switch strings.ToLower(raw) {
		case "true", "1":
			q.EnabledInt = 1
		case "false", "0":
			q.EnabledInt = 0
		default:
			return PageQuery{}, Validation("invalid_enabled_filter", "enabled filter must be true or false")
		}
	}
	return q, nil
}

func isSlugStart(b byte) bool {
	return (b >= 'a' && b <= 'z') || (b >= '0' && b <= '9')
}

func isSlugChar(b byte) bool {
	return isSlugStart(b) || b == '-' || b == '_' || b == '.'
}
