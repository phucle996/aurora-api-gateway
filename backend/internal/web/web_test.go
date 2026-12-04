package web

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestWebSPAServing(t *testing.T) {
	svc, err := NewService(Config{Instance: "web-test"})
	if err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	svc.RegisterRoutes(mux)

	for _, tc := range []struct {
		path string
		want string
	}{
		{"/", "<title>Pulse</title>"},
		{"/healthz", "social-web"},
	} {
		rec := httptest.NewRecorder()
		mux.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, tc.path, nil))
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), tc.want) {
			t.Fatalf("%s: status=%d missing %q", tc.path, rec.Code, tc.want)
		}
	}
}
