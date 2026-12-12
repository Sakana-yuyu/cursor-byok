package backend

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"io"
	"net/http"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	rpc "cursor/gen/aiserverv1/aiserverv1connect"
)

func TestGrokBuildNativeHTTP1(t *testing.T) {
	for _, poll := range []bool{false, true} {
		mode := "sse"
		if poll {
			mode = "poll"
		}
		t.Run(mode, func(t *testing.T) {
			var calls atomic.Int32
			client := grokTestProxy(t, false, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls.Add(1)
				nativeResponse(w)
			}))
			model := grokCatalog(t, client, true).Models[0].Name
			ctx, cancel := context.WithTimeout(t.Context(), 9*time.Second)
			defer cancel()
			id := &ai.BidiRequestId{RequestId: "inference-" + mode}
			bidi := rpc.NewBidiServiceClient(client, grokTestAPI)
			put := func(n int64, m *ai.RunInferenceClientMessage) {
				t.Helper()
				b, err := proto.Marshal(m)
				if err != nil {
					t.Fatal(err)
				}
				a := &ai.BidiAppendRequest{RequestId: id, AppendSeqno: n}
				if poll {
					a.Data = hex.EncodeToString(b)
				} else {
					a.DataBinary = b
				}
				if _, err = bidi.BidiAppend(ctx, connect.NewRequest(a)); err != nil {
					t.Fatal(err)
				}
			}
			var ready, ended bool
			var text strings.Builder
			accept := func(m *ai.RunInferenceServerMessage) {
				t.Helper()
				if m.GetRunReady() != nil {
					if ready || calls.Load() != 0 || m.GetRunReady().GetResolvedModel().GetModelId() != model {
						t.Fatal("握手重复或提前请求上游")
					}
					ready = true
					invocation := nativeInvoke("test", nativeQuestion())
					put(1, invocation)
					put(1, invocation)
					return
				}
				if m.GetInvocationEnd() != nil {
					if !ready || ended || m.GetInvocationEnd().GetError() != nil {
						t.Fatal("调用终态有误")
					}
					ended = true
					put(2, nativeFinish())
					return
				}
				text.WriteString(m.GetInvocationResponse().GetResponse().GetTextPart().GetText())
			}
			put(0, nativeFirst(model))
			put(0, nativeFirst(model))
			if poll {
				inference := rpc.NewInferenceServiceClient(client, grokTestAPI)
				var seq int64
				var eof bool
				for !eof {
					req := &ai.BidiPollRequest{RequestId: id, StartRequest: proto.Bool(seq == 0)}
					stream, err := inference.RunInferencePoll(ctx, connect.NewRequest(req))
					if err != nil {
						t.Fatal(err)
					}
					for stream.Receive() {
						p := stream.Msg()
						if p.Seqno != seq || eof {
							t.Fatalf("轮询序号错误 %d，希望 %d", p.Seqno, seq)
						}
						seq++
						if p.GetEof() {
							eof = true
							continue
						}
						data, err := hex.DecodeString(p.Data)
						m := new(ai.RunInferenceServerMessage)
						if err != nil || proto.Unmarshal(data, m) != nil {
							t.Fatal("轮询数据无法解析")
						}
						accept(m)
					}
					if err := stream.Err(); err != nil {
						t.Fatal(err)
					}
					stream.Close()
				}
			} else {
				data, _ := proto.Marshal(id)
				payload := append([]byte{0, 0, 0, 0, byte(len(data))}, data...)
				req, _ := http.NewRequestWithContext(ctx, "POST", grokTestAPI+rpc.InferenceServiceRunInferenceSSEProcedure, bytes.NewReader(payload))
				req.Header.Set("Content-Type", "application/connect+proto")
				res, err := client.Do(req)
				if err != nil {
					t.Fatal(err)
				}
				defer res.Body.Close()
				if res.Header.Get("Content-Type") != "text/event-stream" || res.StatusCode != 200 {
					t.Fatalf("SSE 未建立 %s", res.Status)
				}
				for {
					var header [5]byte
					if _, err := io.ReadFull(res.Body, header[:]); err != nil {
						t.Fatal(err)
					}
					buf := make([]byte, binary.BigEndian.Uint32(header[1:]))
					if _, err := io.ReadFull(res.Body, buf); err != nil {
						t.Fatal(err)
					}
					if header[0] == 2 {
						if bytes.Contains(buf, []byte("error")) {
							t.Fatal("SSE 结束错误")
						}
						break
					}
					m := new(ai.RunInferenceServerMessage)
					if err := proto.Unmarshal(buf, m); err != nil {
						t.Fatal(err)
					}
					accept(m)
				}
			}
			if !ready || !ended || text.String() != "已完成" || calls.Load() != 1 {
				t.Fatalf("缺少握手、正文或有重复推理 %t %t %s %d", ready, ended, text.String(), calls.Load())
			}
		})
	}
}
