package mitm

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"strconv"
	"strings"

	"cursor/gen/aiserverv1"
	"cursor/internal/i18n"
	"cursor/internal/logger"

	"google.golang.org/protobuf/proto"
)

const bootstrapStatsigPath = "/aiserver.v1.AnalyticsService/BootstrapStatsig"

type grokReply uint8

const (
	grokOriginal grokReply = iota
	grokCompatLoop
	grokLocalDisplay
)

// 账号仍由客户端登录。只在已登录的资料里替换显示名、隐藏头像，不持久化账号副本。
func localGrokDisplay(payload []byte) []byte {
	var me aiserverv1.GetMeResponse
	if proto.Unmarshal(payload, &me) != nil || (me.GetUserId() <= 0 && me.GetAuthId() == "") {
		return nil
	}
	me.FirstName = proto.String("BYOK")
	me.LastName = proto.String(i18n.T(i18n.CurrentLocale(), "picker.local"))
	me.ProfilePictureUrl = nil
	body, err := proto.Marshal(&me)
	if err != nil {
		return nil
	}
	return body
}

func (s *ProxyServer) applyGrokReply(resp *http.Response, reply grokReply) {
	switch reply {
	case grokCompatLoop:
		if rewriteGrokPayload(resp, selectBackendLoop) {
			logger.Infof("Grok Build 本地对话已选择 AgentService，保留原生窗口配置")
		}
	case grokLocalDisplay:
		contentType, _, _ := strings.Cut(resp.Header.Get("Content-Type"), ";")
		if !strings.EqualFold(strings.TrimSpace(contentType), "application/proto") {
			return
		}
		rewriteGrokPayload(resp, func(raw []byte) []byte {
			// 等待官方响应期间可能已切回原账号或直连。
			if !s.routesCursorRelayLocally() || s.grokBuildMode() != "profile" {
				return nil
			}
			return localGrokDisplay(raw)
		})
	}
}

// Molten 用十进制的 31 倍滚动哈希，另一版 Statsig 用 djb2 的 36 进制键。
// 只切换客户端的推理协议，保留窗口选择、账号权限和未识别的服务端字段。
func selectBackendLoop(payload []byte) []byte {
	var msg aiserverv1.BootstrapStatsigResponse
	if proto.Unmarshal(payload, &msg) != nil || !json.Valid([]byte(msg.Config)) {
		return nil
	}
	var cfg map[string]any
	decoder := json.NewDecoder(strings.NewReader(msg.Config))
	decoder.UseNumber()
	if decoder.Decode(&cfg) != nil {
		return nil
	}
	gates, _ := cfg["feature_gates"].(map[string]any)
	changed := false
	for _, key := range []string{"agent_host_local_loop", "1967931573", "1ju43v6"} {
		gate, _ := gates[key].(map[string]any)
		if gate["value"] == true {
			gate["value"] = false
			changed = true
		}
	}
	if !changed {
		return nil
	}
	config, err := json.Marshal(cfg)
	if err != nil {
		return nil
	}
	msg.Config = string(config)
	wire, err := proto.Marshal(&msg)
	if err != nil {
		return nil
	}
	return wire
}

func rewriteGrokPayload(resp *http.Response, rewrite func([]byte) []byte) bool {
	const limit = 2 << 20
	if resp.StatusCode != http.StatusOK || resp.ContentLength > limit {
		return false
	}
	encoding := strings.ToLower(strings.TrimSpace(resp.Header.Get("Content-Encoding")))
	if encoding != "" && encoding != "identity" && encoding != "gzip" {
		return false
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, limit+1))
	// 超限、格式变化或无需调整时仍传递原始字节和原始编码。
	resp.Body = &mirrorBodyPassthrough{head: bytes.NewReader(raw), tail: resp.Body}
	if err != nil || len(raw) > limit {
		return false
	}
	if encoding == "gzip" {
		raw, err = mirrorDecompressRequestBody(raw)
		if err != nil || len(raw) > limit {
			return false
		}
	}
	body := rewrite(raw)
	if body == nil {
		return false
	}
	_ = resp.Body.Close()
	resp.Body = io.NopCloser(bytes.NewReader(body))
	resp.ContentLength = int64(len(body))
	resp.Header.Set("Content-Length", strconv.Itoa(len(body)))
	resp.Header.Del("Content-Encoding")
	resp.Header.Del("Etag")
	resp.Header.Del("Content-MD5")
	resp.Header.Set("Cache-Control", "no-store")
	return true
}
