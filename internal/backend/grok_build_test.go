package backend

import (
	"bytes"
	"context"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	"cursor/gen/aiserverv1"
	"cursor/internal/appdata"
	"cursor/internal/backend/server/config"
	"cursor/internal/certs"
	"cursor/internal/logger"
	"cursor/internal/mitm"
)

const grokTestAPI = "https://api2.cursor.sh"

// 只信任临时 CA，整条连接经过真实 CONNECT 和内置后端。模型供应商仅监听本机。
func grokTestProxy(t *testing.T, h2 bool, provider http.Handler) *http.Client {
	t.Helper()
	return grokProxyWithModel(t, h2, provider, "test-model")
}

func grokProxyWithModel(t *testing.T, h2 bool, provider http.Handler, modelID string, configure ...func(*config.Config)) *http.Client {
	t.Helper()
	client, _ := grokProxyWithConfig(t, h2, provider, modelID, configure...)
	return client
}

func grokProxyWithConfig(t *testing.T, h2 bool, provider http.Handler, modelID string, configure ...func(*config.Config)) (*http.Client, *config.Manager) {
	t.Helper()
	logger.Init()
	root := t.TempDir()
	t.Setenv(appdata.RootDirEnvVar, root)
	for _, name := range []string{"HOME", "USERPROFILE", "APPDATA", "XDG_CONFIG_HOME"} {
		t.Setenv(name, root)
	}
	if err := os.MkdirAll(filepath.Join(root, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	upstream := httptest.NewServer(provider)
	t.Cleanup(upstream.Close)
	cfg := config.DefaultConfig()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	cfg.BackendListenAddr = listener.Addr().String()
	listener.Close()
	model := config.ModelAdapterConfig{
		Type: "openai", ModelID: modelID, DisplayName: "测试模型", TooltipData: "测试",
		BaseURL: upstream.URL + "/v1", APIKey: "test-only-credential",
		OpenAIEndpoint: "/v1/chat/completions", ReasoningEffort: "medium",
	}
	disabled := model
	disabled.Disabled, disabled.ModelID = true, "disabled-model"
	cfg.ModelAdapters = []config.ModelAdapterConfig{disabled, model}
	for _, apply := range configure {
		apply(&cfg)
	}
	store := config.NewStore(filepath.Join(root, "config.yaml"), "")
	if _, err := store.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	host, err := NewHost(store, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := host.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = host.Stop(context.Background()) })
	ca, err := certs.NewPersistentManager(appdata.CACertFilePath(), appdata.CAKeyFilePath())
	if err != nil {
		t.Fatal(err)
	}
	proxy, err := mitm.NewProxyServer("127.0.0.1:0", host.BaseURL(), "", nil, ca)
	if err != nil {
		t.Fatal(err)
	}
	if err := proxy.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = proxy.Stop(context.Background()) })
	roots := x509.NewCertPool()
	roots.AppendCertsFromPEM(ca.CACertPEM())
	tr := &http.Transport{Proxy: http.ProxyURL(&url.URL{Scheme: "http", Host: proxy.Snapshot().ListenAddr}), TLSClientConfig: &tls.Config{RootCAs: roots}, ForceAttemptHTTP2: h2}
	t.Cleanup(tr.CloseIdleConnections)
	return &http.Client{Transport: tr, Timeout: 15 * time.Second}, host.ConfigManager()
}

func grokCatalog(t *testing.T, client *http.Client, glass bool) *aiserverv1.AvailableModelsResponse {
	t.Helper()
	req := connect.NewRequest(&aiserverv1.AvailableModelsRequest{UseModelParameters: proto.Bool(true), UseReactModelPicker: proto.Bool(true)})
	if glass {
		req.Header().Set("X-Cursor-Client-App", "glass")
	}
	resp, err := connect.NewClient[aiserverv1.AvailableModelsRequest, aiserverv1.AvailableModelsResponse](client, grokTestAPI+"/aiserver.v1.AiService/AvailableModels").CallUnary(t.Context(), req)
	if err != nil {
		t.Fatal(err)
	}
	if len(resp.Msg.Models) != 1 || resp.Msg.Models[0].GetClientDisplayName() != "测试模型" {
		t.Fatalf("应只提供已启用的本地模型，实际模型数 %d", len(resp.Msg.Models))
	}
	data, _ := proto.Marshal(resp.Msg)
	if bytes.Contains(data, []byte("test-only-credential")) {
		t.Fatal("目录泄漏供应商凭据")
	}
	return resp.Msg
}

func TestGrokBuildPicker(t *testing.T) {
	client := grokTestProxy(t, false, http.NotFoundHandler())
	legacy := grokCatalog(t, client, false)
	if legacy.GetDisplayConfiguration().GetNamedModelsViewConfig().GetNamedViewToRoutedModelViewToggle() == nil {
		t.Fatal("旧客户端的选择器发生变化")
	}
	catalog := grokCatalog(t, client, true)
	display := catalog.GetDisplayConfiguration()
	if len(catalog.ModelNames) != 1 || catalog.ModelNames[0] != catalog.Models[0].Name || !display.GetRoutedModelViewConfig().GetHideRoutedModelView() || display.GetNamedModelsViewConfig().GetNamedViewToRoutedModelViewNoButton() == nil {
		t.Fatal("Grok Build 未返回本地模型名称列表或仍显示官方路由按钮")
	}
}

func TestGrokBuildRejectsInvalidRequests(t *testing.T) {
	client := grokTestProxy(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		t.Error("无效请求不应调用模型")
		w.WriteHeader(http.StatusBadRequest)
	}))
	ctx, cancel := context.WithTimeout(t.Context(), 8*time.Second)
	defer cancel()
	poll := connect.NewClient[agentv1.BidiPollRequest, agentv1.BidiPollResponse](client, grokTestAPI+"/agent.v1.AgentService/RunPoll")
	result, err := poll.CallServerStream(ctx, connect.NewRequest(&agentv1.BidiPollRequest{}))
	if err != nil {
		t.Fatal(err)
	}
	if result.Receive() || connect.CodeOf(result.Err()) != connect.CodeInvalidArgument {
		t.Fatalf("空轮询标识未被拒绝，错误 %v", result.Err())
	}
	stream := connect.NewClient[agentv1.AgentClientMessage, agentv1.AgentServerMessage](client, grokTestAPI+"/agent.v1.AgentService/Run").CallBidiStream(ctx)
	defer stream.CloseResponse()
	defer stream.CloseRequest()
	// 服务端可能在首帧写完前就拒绝请求。Connect 此时在 Send 返回包装过的 EOF，
	// 仍须从 Receive 取得并核对真实的 RPC 错误，不能把断流本身当作拒绝成功。
	if err := stream.Send(&agentv1.AgentClientMessage{}); err != nil && !errors.Is(err, io.EOF) {
		t.Fatal(err)
	}
	if _, err := stream.Receive(); connect.CodeOf(err) != connect.CodeInvalidArgument {
		t.Fatalf("无效双向流首帧未被拒绝，错误 %v", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "https://api2direct.cursor.sh/healthz", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Host = "api2.cursor.sh"
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.ProtoMajor != 2 || resp.StatusCode != http.StatusOK {
		t.Fatalf("合法的跨域名连接失败，协议 %s，状态码 %d", resp.Proto, resp.StatusCode)
	}
	req.Host = "invalid.example"
	resp, err = client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusMisdirectedRequest {
		t.Fatalf("意外的内层域名未被拒绝，状态码 %d", resp.StatusCode)
	}
}

func TestGrokBuildRun(t *testing.T) {
	for _, scenario := range []string{"RunPoll", "Run", "RunSSE", "RunSSE-hex", "Run-pinned"} {
		t.Run(scenario, func(t *testing.T) {
			mode, legacy := strings.CutSuffix(scenario, "-hex")
			mode, pinned := strings.CutSuffix(mode, "-pinned")
			var calls atomic.Int32
			withTool := !legacy
			heartbeat := make(chan struct{}, 1)
			client := grokProxyWithModel(t, mode == "Run", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				pass := calls.Add(1)
				var payload struct {
					Model    string
					Messages json.RawMessage
				}
				if r.URL.Path != "/v1/chat/completions" || json.NewDecoder(r.Body).Decode(&payload) != nil || payload.Model != "test-model" || r.Header.Get("Authorization") != "Bearer test-only-credential" {
					t.Error("请求路由或供应商凭据错误")
					w.WriteHeader(400)
					return
				}
				w.Header().Set("Content-Type", "text/event-stream")
				if mode == "RunPoll" && pass == 1 {
					// 长时间没有增量时，空切片会触发客户端指数退避。
					select {
					case <-heartbeat:
					case <-r.Context().Done():
						return
					case <-time.After(6 * time.Second):
						t.Error("等待模型首个增量期间未收到轮询心跳")
					}
				}
				if withTool && pass == 1 {
					fmt.Fprint(w, `data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_read","type":"function","function":{"name":"Read","arguments":"{\"path\":\"sample.txt\"}"}}]},"finish_reason":"tool_calls"}]}`+"\n\ndata: [DONE]\n\n")
					return
				}
				if withTool && !bytes.Contains(payload.Messages, []byte("grok-read-result")) {
					t.Error("模型没有收到客户端工具输出")
				}
				fmt.Fprint(w, "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"收到\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
			}), "test-model", func(c *config.Config) {
				if pinned {
					c.Routing.GrokBuildMode = "compat"
					c.Routing.GrokBuildModelID = "selected-channel"
					c.ModelAdapters[1].ID = c.Routing.GrokBuildModelID
					other := c.ModelAdapters[1]
					other.ID, other.ModelID = "another-channel", "other"
					c.ModelAdapters = append([]config.ModelAdapterConfig{other}, c.ModelAdapters...)
				}
			})
			id := "grok-test-" + scenario
			model := "client-default"
			if !pinned {
				model = grokCatalog(t, client, true).Models[0].Name
			}
			if mode == "RunPoll" {
				model = "default"
			}
			ctx, cancel := context.WithTimeout(t.Context(), 12*time.Second)
			defer cancel()
			action := &agentv1.UserMessageAction{
				UserMessage:    &agentv1.UserMessage{Text: "你好", MessageId: "message-" + id, Mode: agentv1.AgentMode_AGENT_MODE_AGENT},
				RequestContext: &agentv1.RequestContext{EnvInfoComplete: proto.Bool(true), Env: &agentv1.RequestContextEnv{WorkspacePaths: []string{t.TempDir()}}},
			}
			msg := &agentv1.AgentClientMessage{Message: &agentv1.AgentClientMessage_RunRequest{RunRequest: &agentv1.AgentRunRequest{
				ConversationId: proto.String("conversation-" + id), RunId: proto.String(id), RequestedModel: &agentv1.RequestedModel{ModelId: model},
				Action: &agentv1.ConversationAction{Action: &agentv1.ConversationAction_UserMessageAction{UserMessageAction: action}},
			}}}
			path := grokTestAPI + "/agent.v1.AgentService/" + mode
			var answer strings.Builder
			var ended bool
			var reads int
			blobs := make(map[string][]byte)
			var savedAnswer bool
			var send func(*agentv1.AgentClientMessage) error
			accept := func(m *agentv1.AgentServerMessage) {
				if tool := m.GetExecServerMessage(); tool.GetReadArgs() != nil {
					reads++
					success := &agentv1.ReadSuccess{Path: tool.GetReadArgs().GetPath(), TotalLines: 1, Output: &agentv1.ReadSuccess_Content{Content: "grok-read-result"}}
					reply := &agentv1.ExecClientMessage{Id: tool.Id, ExecId: tool.ExecId, Message: &agentv1.ExecClientMessage_ReadResult{
						ReadResult: &agentv1.ReadResult{Result: &agentv1.ReadResult_Success{Success: success}},
					}}
					if err := send(&agentv1.AgentClientMessage{Message: &agentv1.AgentClientMessage_ExecClientMessage{ExecClientMessage: reply}}); err != nil {
						t.Fatal(err)
					}
				}
				if kv := m.GetKvServerMessage(); kv.GetSetBlobArgs() != nil {
					args := kv.GetSetBlobArgs()
					hash := sha256.Sum256(args.GetBlobData())
					if !bytes.Equal(hash[:], args.GetBlobId()) {
						t.Fatal("内容与 Blob ID 不一致")
					}
					reply := &agentv1.KvClientMessage{Id: kv.Id, Message: &agentv1.KvClientMessage_SetBlobResult{SetBlobResult: &agentv1.SetBlobResult{}}}
					if err := send(&agentv1.AgentClientMessage{Message: &agentv1.AgentClientMessage_KvClientMessage{KvClientMessage: reply}}); err != nil {
						t.Fatal(err)
					}
					blobs[string(hash[:])] = args.GetBlobData()
				}
				if state := m.GetConversationCheckpointUpdate(); state != nil {
					for field, ids := range map[string][][]byte{"turns": state.Turns, "root_prompt_messages_json": state.RootPromptMessagesJson, "summary_archives": state.SummaryArchives} {
						for _, ref := range ids {
							if len(ref) != sha256.Size {
								t.Fatalf("%s 收到 %d 字节，要求 32 字节的 Blob ID", field, len(ref))
							}
							data, ok := blobs[string(ref)]
							if !ok {
								t.Fatalf("%s 引用了未确认的 Blob", field)
							}
							if field == "root_prompt_messages_json" {
								if !json.Valid(data) {
									t.Fatal("回放消息不是 JSON")
								}
								savedAnswer = savedAnswer || bytes.Contains(data, []byte("收到"))
							}
						}
					}
				}
				u := m.GetInteractionUpdate()
				if u.GetSummaryStarted() != nil || u.GetSummaryCompleted() != nil || u.GetSummary() != nil {
					t.Errorf("普通回复不应触发上下文总结，收到 %T", u.GetMessage())
				}
				if u.GetHeartbeat() != nil {
					select {
					case heartbeat <- struct{}{}:
					default:
					}
				}
				answer.WriteString(u.GetTextDelta().GetText())
				if u.GetTurnEnded() != nil {
					ended = true
				}
			}
			if mode == "Run" {
				stream := connect.NewClient[agentv1.AgentClientMessage, agentv1.AgentServerMessage](client, path).CallBidiStream(ctx)
				stream.RequestHeader().Set("X-Request-Id", id)
				send = stream.Send
				defer stream.CloseResponse()
				if err := stream.Send(msg); err != nil {
					t.Fatal(err)
				}
				defer stream.CloseRequest()
				for {
					v, err := stream.Receive()
					if errors.Is(err, io.EOF) {
						break
					}
					if err != nil {
						t.Fatal(err)
					}
					accept(v)
				}
			} else {
				rid := &aiserverv1.BidiRequestId{RequestId: id}
				bidi := connect.NewClient[aiserverv1.BidiAppendRequest, aiserverv1.BidiAppendResponse](client, grokTestAPI+"/aiserver.v1.BidiService/BidiAppend")
				var seqno int64
				send = func(input *agentv1.AgentClientMessage) error {
					wire, err := proto.Marshal(input)
					if err != nil {
						return err
					}
					appendReq := &aiserverv1.BidiAppendRequest{RequestId: rid, AppendSeqno: seqno, DataBinary: wire}
					seqno++
					if legacy {
						appendReq.DataBinary = nil
						appendReq.Data = hex.EncodeToString(wire)
					}
					_, err = bidi.CallUnary(ctx, connect.NewRequest(appendReq))
					return err
				}
				if err := send(msg); err != nil {
					t.Fatal(err)
				}
				if mode == "RunPoll" {
					poll := connect.NewClient[agentv1.BidiPollRequest, agentv1.BidiPollResponse](client, path)
					request := &agentv1.BidiPollRequest{RequestId: &agentv1.BidiRequestId{RequestId: id}, StartRequest: proto.Bool(true)}
					var seq int64
					var eof bool
					for !eof {
						stream, err := poll.CallServerStream(ctx, connect.NewRequest(request))
						if err != nil {
							t.Fatal(err)
						}
						for stream.Receive() {
							part := stream.Msg()
							if part.GetEof() {
								eof = true
								continue
							}
							if eof || part.Seqno != seq {
								t.Fatalf("轮询序号 %d，期望 %d", part.Seqno, seq)
							}
							seq++
							b, err := hex.DecodeString(part.Data)
							m := &agentv1.AgentServerMessage{}
							if err != nil || proto.Unmarshal(b, m) != nil {
								t.Fatal("轮询消息编码错误")
							}
							accept(m)
						}
						if err := stream.Err(); err != nil {
							t.Fatal(err)
						}
						request.StartRequest = nil
					}
				} else {
					// 旧客户端接收 text/event-stream 标头下的 Connect 二进制帧。
					payload, _ := proto.Marshal(rid)
					body := append([]byte{0, 0, 0, 0, byte(len(payload))}, payload...)
					req, _ := http.NewRequestWithContext(ctx, "POST", path, bytes.NewReader(body))
					req.Header.Set("Content-Type", "application/connect+proto")
					resp, err := client.Do(req)
					if err != nil {
						t.Fatal(err)
					}
					defer resp.Body.Close()
					if resp.Header.Get("Content-Type") != "text/event-stream" || resp.Header.Get("X-Cursor-Agent-Transport-Mode") != "http1_sse" {
						t.Fatal("旧版响应类型或传输模式错误")
					}
					for {
						var hdr [5]byte
						if _, err := io.ReadFull(resp.Body, hdr[:]); err != nil {
							t.Fatal(err)
						}
						frame := make([]byte, binary.BigEndian.Uint32(hdr[1:]))
						if _, err := io.ReadFull(resp.Body, frame); err != nil {
							t.Fatal(err)
						}
						if hdr[0] == 2 {
							break
						}
						m := &agentv1.AgentServerMessage{}
						if err := proto.Unmarshal(frame, m); err != nil {
							t.Fatal(err)
						}
						accept(m)
					}
				}
			}
			wantReads := 0
			if withTool {
				wantReads = 1
			}
			if !savedAnswer {
				t.Fatal("未从检查点还原助手回复")
			}
			if answer.String() != "收到" || !ended || reads != wantReads || calls.Load() != int32(1+wantReads) {
				t.Fatalf("文本=%q，结束=%t，供应商调用=%d", answer.String(), ended, calls.Load())
			}
		})
	}
}
