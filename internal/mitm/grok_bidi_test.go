package mitm

import (
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/logger"
)

func TestGrokBuildCompanionBidi(t *testing.T) {
	logger.Init()
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		_, _ = io.WriteString(w, "local")
	}))
	defer local.Close()
	p, err := NewProxyServer("127.0.0.1:0", local.URL, "", &grokRoutingConfig{mode: "connected"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	subscribed := make(chan struct{})
	release := make(chan struct{})
	p.proxy.Tr.RegisterProtocol("https", testGrokTransport(func(r *http.Request) (*http.Response, error) {
		if strings.HasSuffix(r.URL.Path, "SSE") {
			close(subscribed)
			select {
			case <-release:
			case <-r.Context().Done():
				return nil, r.Context().Err()
			}
		}
		b, err := io.ReadAll(r.Body)
		if err != nil {
			return nil, err
		}
		return &http.Response{StatusCode: 200, Body: io.NopCloser(bytes.NewReader(append([]byte("official:"), b...))), Header: make(http.Header), Request: r}, nil
	}))
	handler := p.newAgentServer().Handler
	send := func(path, id, auth string, body []byte, framed bool) string {
		if framed {
			header := make([]byte, 5)
			binary.BigEndian.PutUint32(header[1:], uint32(len(body)))
			body = append(header, body...)
		}
		req := httptest.NewRequest("POST", "https://api2.cursor.sh"+path, bytes.NewReader(body))
		req.URL.Scheme, req.URL.Host = "", ""
		req.Header.Set("X-Request-Id", id)
		req.Header.Set("Authorization", "Bearer "+auth)
		req.Header.Set("Content-Type", "application/proto")
		if framed {
			req.Header.Set("Content-Type", "application/connect+proto")
		}
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, req)
		if w.Code != 200 {
			t.Errorf("HTTP %d %s", w.Code, path)
		}
		if bytes.Equal(w.Body.Bytes(), append([]byte("official:"), body...)) {
			return "official"
		}
		return w.Body.String()
	}
	marshal := func(m proto.Message) []byte {
		b, err := proto.Marshal(m)
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	const appendPath = "/aiserver.v1.BidiService/BidiAppend"
	id := &ai.BidiRequestId{RequestId: "voice-session"}
	audio := marshal(&ai.SttClientMessage{Payload: &ai.SttClientMessage_Config{Config: &ai.SttConfig{Language: proto.String("zh")}}})
	app := marshal(&ai.BidiAppendRequest{RequestId: id, DataBinary: audio})
	end := make(chan string, 1)
	subscriber := marshal(id)
	go func() { end <- send("/aiserver.v1.AiService/StreamSttSSE", id.RequestId, "alice", subscriber, true) }()
	select {
	case <-subscribed:
	case <-time.After(3 * time.Second):
		close(release)
		t.Fatal("未收到语音订阅")
	}
	check := func(want, header, auth string, data []byte) {
		t.Helper()
		if got := send(appendPath, header, auth, data, false); got != want {
			t.Errorf("上传分流不正确，预期 %s 得到 %s", want, got)
		}
	}
	check("official", id.RequestId, "alice", app)
	chunk := marshal(&ai.SttClientMessage{Payload: &ai.SttClientMessage_Audio{Audio: &ai.SttAudioChunk{Pcm16: []byte{1, 0, 2, 0}}}})
	check("official", id.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: id, DataBinary: chunk, AppendSeqno: 1}))
	stop := marshal(&ai.SttClientMessage{Payload: &ai.SttClientMessage_Control{Control: &ai.SttControl{Type: ai.SttControl_TYPE_STOP}}})
	check("official", id.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: id, DataBinary: stop, AppendSeqno: 2}))
	check("local", id.RequestId, "other", app)
	check("local", "local-chat", "alice", app)
	check("local", id.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: &ai.BidiRequestId{RequestId: "local-chat"}, DataBinary: audio}))
	chat := marshal(&ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_RunRequest{RunRequest: &ai.RunInferenceRunRequest{ConversationId: "本地对话", RequestedModel: &ai.InferenceRequestedModel{ModelId: "model"}}}})
	check("local", id.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: id, DataBinary: chat}))
	close(release)
	if got := <-end; got != "official" {
		t.Error("语音下行被改写")
	}
	check("local", id.RequestId, "alice", app)
	poll := &ai.BidiPollRequest{RequestId: id, StartRequest: proto.Bool(true)}
	if send("/aiserver.v1.AiService/StreamSttPoll", id.RequestId, "alice", marshal(poll), true) != "official" {
		t.Error("轮询订阅未转发")
	}
	check("official", id.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: id, Data: hex.EncodeToString(audio)}))
	early := &ai.BidiRequestId{RequestId: "early"}
	body := marshal(&ai.BidiAppendRequest{RequestId: early, DataBinary: audio})
	go func() { end <- send(appendPath, early.RequestId, "alice", body, false) }()
	select {
	case <-end:
		t.Error("上传先到时应等候同一会话的订阅")
	case <-time.After(20 * time.Millisecond):
		sub := marshal(&ai.BidiPollRequest{RequestId: early, StartRequest: proto.Bool(true)})
		send("/aiserver.v1.AiService/StreamSttPoll", early.RequestId, "alice", sub, true)
		if got := <-end; got != "official" {
			t.Error("先到的上传未归入后到的语音订阅")
		}
	}
	review := &ai.BidiRequestId{RequestId: "review"}
	send("/aiserver.v1.AiService/StreamBugBotAgenticPoll", review.RequestId, "alice", marshal(&ai.BidiPollRequest{RequestId: review, StartRequest: proto.Bool(true)}), true)
	reviewStart := marshal(&ai.StreamBugBotAgenticClientMessage{Message: &ai.StreamBugBotAgenticClientMessage_Start{Start: &ai.StreamBugBotRequest{GitDiff: &ai.GitDiff{}, SessionId: proto.String("session-test")}}})
	check("official", review.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: review, DataBinary: reviewStart}))
	check("local", review.RequestId, "alice", marshal(&ai.BidiAppendRequest{RequestId: review, DataBinary: chat}))
}
