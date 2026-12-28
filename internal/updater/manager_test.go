package updater

import (
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"testing"
)

type updateTestTransport func(*http.Request) (*http.Response, error)

func (f updateTestTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	return f(r)
}

func TestShutdownDoesNotReportUpdateFailure(t *testing.T) {
	for _, duringDownload := range []bool{false, true} {
		t.Run(fmt.Sprintf("download=%v", duringDownload), func(t *testing.T) {
			manager := NewManager(nil)
			defer manager.Shutdown()
			platform, err := currentPlatformKey()
			if err != nil {
				t.Fatal(err)
			}
			client := &http.Client{Transport: updateTestTransport(func(r *http.Request) (*http.Response, error) {
				if duringDownload && strings.HasSuffix(r.URL.Path, "update.json") {
					body := fmt.Sprintf(`{"version":"999.0.0","platforms":{"%s":{"url":"https://example.invalid/app.zip","size":123,"checksum":"sha256:%s"}}}`, platform, strings.Repeat("0", 64))
					return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(strings.NewReader(body))}, nil
				}
				manager.Shutdown()
				return nil, r.Context().Err()
			})}
			manager.client, manager.downloadClient = client, client
			manager.checkNow(false)
			if manager.ctx.Err() == nil || manager.state == StateError {
				t.Fatalf("正常退出取消请求不应被当作更新失败，当前状态 %s", manager.state)
			}
		})
	}
}

func TestUpdateInfoFromManifestIgnoresMissingLinuxAsset(t *testing.T) {
	t.Parallel()

	info, err := updateInfoFromManifest(manifest{Version: "0.0.46", Platforms: map[string]manifestPlatform{}}, "linux-x64")
	if err != nil {
		t.Fatal(err)
	}
	if info != nil {
		t.Fatalf("info = %#v, want nil", info)
	}
}

func TestUpdateInfoFromManifestRejectsInvalidCurrentAsset(t *testing.T) {
	t.Parallel()

	_, err := updateInfoFromManifest(manifest{
		Version: "0.0.46",
		Platforms: map[string]manifestPlatform{
			"linux-x64": {URL: "https://example.invalid/update.tar.gz", Size: 1, Checksum: "sha256:not-a-checksum"},
		},
	}, "linux-x64")
	if err == nil || !strings.Contains(err.Error(), "checksum") {
		t.Fatalf("error = %v, want checksum validation error", err)
	}
}

func TestUpdateInfoFromManifestRejectsMissingNonLinuxAsset(t *testing.T) {
	t.Parallel()

	_, err := updateInfoFromManifest(manifest{Platforms: map[string]manifestPlatform{}}, "windows-x64")
	if !errors.Is(err, errNoSupportedAsset) {
		t.Fatalf("error = %v, want %v", err, errNoSupportedAsset)
	}
}

func TestArchiveSuffixStripsQueryString(t *testing.T) {
	t.Parallel()

	cases := map[string]string{
		"https://example.invalid/app.zip?sig=abc":     ".zip",
		"https://example.invalid/app.tar.gz?x=1#frag": ".tar.gz",
		"https://example.invalid/app.zip":             ".zip",
		"https://example.invalid/update.tar.gz":       ".tar.gz",
		"https://example.invalid/app.zip?sig=a&b=c":   ".zip",
	}
	for url, want := range cases {
		if got := archiveSuffix(url); got != want {
			t.Fatalf("archiveSuffix(%q) = %q, want %q", url, got, want)
		}
	}
}
