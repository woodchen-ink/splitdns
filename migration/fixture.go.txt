// Generate a synthetic SQLite/API fixture with the original Go implementation.
// Run from server/: go run ../migration/fixture.go -out <new-directory>
package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"time"

	"github.com/woodchen-ink/splitdns/server/config"
	"github.com/woodchen-ink/splitdns/server/database"
	"github.com/woodchen-ink/splitdns/server/initapp"
	"github.com/woodchen-ink/splitdns/server/model"
	"github.com/woodchen-ink/splitdns/server/router"
)

type example struct {
	Scenario string          `json:"scenario"`
	Method   string          `json:"method"`
	Path     string          `json:"path"`
	Status   int             `json:"status"`
	Body     json.RawMessage `json:"body"`
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	out := flag.String("out", "", "new directory for synthetic migration fixtures")
	flag.Parse()
	if *out == "" {
		flag.Usage()
		os.Exit(2)
	}
	must(os.Mkdir(*out, 0o700))
	cfg := config.New(*out, filepath.Join(*out, "no-static-needed"))
	must(initapp.Init(cfg))
	h := router.New(cfg)
	cases := make([]example, 0)
	get := func(scenario, path string, want int) {
		req := httptest.NewRequest(http.MethodGet, path, nil)
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		body := bytes.TrimSpace(rec.Body.Bytes())
		if rec.Code != want || !json.Valid(body) {
			panic(fmt.Sprintf("%s %s: got status %d, expected JSON %d", scenario, path, rec.Code, want))
		}
		cases = append(cases, example{scenario, http.MethodGet, path, rec.Code, body})
	}
	get("logged-out", "/api/healthz", 200)
	get("logged-out", "/api/auth/session", 200)
	get("logged-out", "/api/credentials", 401)
	get("logged-out", "/api/hostnames", 401)

	ts := time.Date(2026, 1, 2, 10, 30, 0, 0, time.FixedZone("CST", 8*3600))
	must(database.DB.Create(&model.Account{
		ID: model.AccountRowID, RemoteID: 42, Username: "fixture", Nickname: "迁移夹具",
		Email: "fixture@example.invalid", AccessToken: "fixture-only-access", RefreshToken: "fixture-only-refresh",
		Scope: "read", UpdatedAt: ts, LoggedInAt: ts, ExpiresAt: ts.AddDate(70, 0, 0),
	}).Error)
	must(database.DB.Create(&model.Credential{
		ID: 11, Kind: model.CredCloudflare, Name: "fixture Cloudflare",
		APIToken: "fixture-only-cloudflare", CreatedAt: ts, UpdatedAt: ts,
	}).Error)
	must(database.DB.Create(&model.Credential{
		ID: 12, Kind: model.CredDNSPod, Name: "fixture DNSPod",
		SecretID: "fixture-only-id", SecretKey: "fixture-only-key", CreatedAt: ts, UpdatedAt: ts,
	}).Error)
	must(database.DB.Exec(`INSERT INTO origin(id,created_at,updated_at,name,kind,value,address,sni)
		VALUES (21,?,?,?,?,?,?,?)`, ts, ts, "回源夹具", "saas_custom", "origin.example.invalid", "192.0.2.10,2001:db8::10", "origin.example.invalid").Error)
	for _, host := range []model.Hostname{
		{ID: 31, CreatedAt: ts, UpdatedAt: ts, Hostname: "assets.example.invalid", ParentZone: "example.invalid", SaaSZone: "example.invalid", DNSPodDomain: "assets.example.invalid", CFCredentialID: 11, DNSPodCredentialID: 12, Enabled: true},
		{ID: 32, CreatedAt: ts, UpdatedAt: ts, Hostname: "direct.example.invalid", DNSPodDomain: "example.invalid", DNSPodCredentialID: 12, Enabled: false},
	} {
		must(database.DB.Create(&host).Error)
	}
	must(database.DB.Exec(`INSERT INTO route(id,hostname_id,line,origin_id,kind,value)
		VALUES (41,31,'默认',21,'',''),(42,32,'默认',0,'ip','192.0.2.20,2001:db8::20')`).Error)
	must(database.DB.Create(&model.Plan{ID: 51, CreatedAt: ts, UpdatedAt: ts, HostnameID: 31, Kind: model.PlanSetup, Status: model.PlanRunning}).Error)
	must(database.DB.Create(&model.Step{ID: 61, PlanID: 51, Seq: 1, Key: "fixture.manual", Title: "人工步骤", Mode: model.StepManual, Status: model.StepSkipped, Verifiable: false, StartedAt: &ts}).Error)
	for _, path := range []string{"/api/auth/session", "/api/credentials", "/api/origins", "/api/hostnames", "/api/hostnames/31", "/api/hostnames/32"} {
		get("logged-in", path, 200)
	}
	get("logged-in", "/api/fixture-missing", 404)
	contract, err := json.MarshalIndent(cases, "", "  ")
	must(err)
	for _, secret := range [][]byte{[]byte("fixture-only-access"), []byte("fixture-only-refresh"), []byte("fixture-only-cloudflare"), []byte("fixture-only-id"), []byte("fixture-only-key")} {
		if bytes.Contains(contract, secret) {
			panic("synthetic secret was exposed by an API response")
		}
	}
	must(os.WriteFile(filepath.Join(*out, "api.json"), append(contract, '\n'), 0o600))
	must(database.DB.Exec("PRAGMA wal_checkpoint(TRUNCATE)").Error)
	must(database.Close())
}
