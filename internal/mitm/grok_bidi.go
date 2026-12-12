package mitm

import (
	"bytes"
	"crypto/sha256"
	"io"
	"net/http"
	"strings"
	"sync"
	"time"
	"unicode"

	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	ai "cursor/gen/aiserverv1"
	"cursor/internal/backend/agent/protocol"
)

// HTTP/1.1 下，语音、审查和本地聊天共用 BidiAppend。只有先收到与官方订阅匹配的请求才允许分流。
type grokBidiStreams struct {
	mu      sync.Mutex
	active  map[[32]byte]*grokBidiStream
	changed chan struct{}
}

type grokBidiStream struct {
	method  string
	expires time.Time
}

func grokBidiKey(r *http.Request) [32]byte {
	return sha256.Sum256([]byte(strings.ToLower(strings.TrimSuffix(r.Host, ":443")) + "\x00" + r.Header.Get("X-Request-Id") + "\x00" + r.Header.Get("Authorization") + "\x00" + r.Header.Get("Cookie")))
}

func grokBidiBody(r *http.Request, limit int64) []byte {
	if r.Body == nil || r.ContentLength > limit {
		return nil
	}
	data, err := io.ReadAll(io.LimitReader(r.Body, limit+1))
	r.Body = &mirrorBodyPassthrough{head: bytes.NewReader(data), tail: r.Body}
	if err != nil || int64(len(data)) > limit {
		return nil
	}
	decoded, detail := mirrorDecodeRequestBody(r, data)
	if detail != "" || int64(len(decoded)) > limit {
		return nil
	}
	return decoded
}

func (streams *grokBidiStreams) subscribe(r *http.Request, official bool) func() {
	path := r.URL.Path
	poll := strings.HasSuffix(path, "Poll")
	method := strings.TrimSuffix(strings.TrimSuffix(path, "Poll"), "SSE")
	if method == path {
		return nil
	}
	switch method {
	case "/aiserver.v1.AiService/StreamStt", "/aiserver.v1.AiService/StreamBugBotAgentic", "/aiserver.v1.HealthService/StreamBidi":
		if !official {
			return nil
		}
	case "/aiserver.v1.InferenceService/RunInference", "/agent.v1.AgentService/Run":
		method = ""
	default:
		return nil
	}
	id := r.Header.Get("X-Request-Id")
	if id == "" || len(id) > 256 {
		return nil
	}
	if official {
		decoded, err := bidiStreamRequestID(r, grokBidiBody(r, 4096), poll)
		if err != "" || decoded != id {
			return nil
		}
	}
	key := grokBidiKey(r)
	now := time.Now()
	streams.mu.Lock()
	defer streams.mu.Unlock()
	if streams.active == nil {
		streams.active = make(map[[32]byte]*grokBidiStream)
	}
	for k, s := range streams.active {
		if !s.expires.IsZero() && now.After(s.expires) {
			delete(streams.active, k)
		}
	}
	current := streams.active[key]
	if current == nil && len(streams.active) >= 128 {
		return nil
	}
	if current != nil && current.method != method {
		method = ""
	}
	entry := &grokBidiStream{method: method}
	if poll {
		entry.expires = now.Add(time.Minute)
	}
	streams.active[key] = entry
	if streams.changed != nil {
		close(streams.changed)
		streams.changed = nil
	}
	if poll {
		return nil
	}
	return func() {
		streams.mu.Lock()
		defer streams.mu.Unlock()
		if streams.active[key] == entry {
			delete(streams.active, key)
		}
	}
}

// 客户端并发建立下行和发送首包。上传先到时只短暂等待订阅，超时仍走本地。
func (streams *grokBidiStreams) lookup(r *http.Request) *grokBidiStream {
	key := grokBidiKey(r)
	deadline := time.NewTimer(150 * time.Millisecond)
	defer deadline.Stop()
	for {
		streams.mu.Lock()
		if s := streams.active[key]; s != nil {
			streams.mu.Unlock()
			return s
		}
		if streams.changed == nil {
			streams.changed = make(chan struct{})
		}
		changed := streams.changed
		streams.mu.Unlock()
		select {
		case <-changed:
		case <-deadline.C:
			return nil
		case <-r.Context().Done():
			return nil
		}
	}
}

func (streams *grokBidiStreams) matches(r *http.Request) bool {
	id := r.Header.Get("X-Request-Id")
	if r.Method != http.MethodPost || r.URL.RawPath != "" || id == "" || len(id) > 256 || !strings.EqualFold(strings.TrimSpace(strings.SplitN(r.Header.Get("Content-Type"), ";", 2)[0]), "application/proto") {
		return false
	}
	stream := streams.lookup(r)
	if stream == nil || stream.method == "" || !stream.expires.IsZero() && time.Now().After(stream.expires) {
		return false
	}
	var appendReq ai.BidiAppendRequest
	if proto.Unmarshal(grokBidiBody(r, 8<<20), &appendReq) != nil || appendReq.GetRequestId().GetRequestId() != id || appendReq.AppendSeqno < 0 || len(appendReq.ProtoReflect().GetUnknown()) != 0 {
		return false
	}
	data, err := protocol.BidiAppendPayload(appendReq.Data, appendReq.DataBinary)
	if err != nil || len(data) == 0 {
		return false
	}
	// 语音配置与本地握手的字段 1、3 在 wire 层完全重叠，不能仅凭反序列化成功判断请求归属。
	if appendReq.AppendSeqno == 0 {
		var local ai.RunInferenceClientMessage
		if proto.Unmarshal(data, &local) == nil && local.GetRunRequest().GetRequestedModel() != nil {
			return false
		}
		var agent agentv1.AgentClientMessage
		if proto.Unmarshal(data, &agent) == nil {
			run := agent.GetRunRequest()
			if run.GetAction() != nil || run.GetRequestedModel() != nil || run.GetConversationState() != nil {
				return false
			}
		}
	}
	switch stream.method {
	case "/aiserver.v1.AiService/StreamStt":
		var msg ai.SttClientMessage
		if !grokBidiDecode(data, &msg) {
			return false
		}
		switch v := msg.Payload.(type) {
		case *ai.SttClientMessage_Config:
			if appendReq.AppendSeqno != 0 || len(v.Config.ProtoReflect().GetUnknown()) != 0 || strings.IndexFunc(v.Config.GetLanguage(), unicode.IsControl) >= 0 {
				return false
			}
			for _, term := range v.Config.Keyterms {
				if strings.IndexFunc(term, unicode.IsControl) >= 0 {
					return false
				}
			}
			return true
		case *ai.SttClientMessage_Audio:
			return appendReq.AppendSeqno > 0 && len(v.Audio.Pcm16) > 0 && len(v.Audio.ProtoReflect().GetUnknown()) == 0
		case *ai.SttClientMessage_Control:
			return appendReq.AppendSeqno > 0 && (v.Control.Type == ai.SttControl_TYPE_STOP || v.Control.Type == ai.SttControl_TYPE_CANCEL) && len(v.Control.ProtoReflect().GetUnknown()) == 0
		}
	case "/aiserver.v1.AiService/StreamBugBotAgentic":
		var msg ai.StreamBugBotAgenticClientMessage
		if !grokBidiDecode(data, &msg) {
			return false
		}
		if appendReq.AppendSeqno == 0 {
			return msg.GetStart() != nil && len(msg.GetStart().ProtoReflect().GetUnknown()) == 0
		}
		return msg.GetExecClientMessage() != nil || msg.GetExecClientControlMessage() != nil
	case "/aiserver.v1.HealthService/StreamBidi":
		return grokBidiDecode(data, &ai.HealthRequest{})
	}
	return false
}

func grokBidiDecode(data []byte, msg proto.Message) bool {
	return proto.Unmarshal(data, msg) == nil && len(msg.ProtoReflect().GetUnknown()) == 0
}
