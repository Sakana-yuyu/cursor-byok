package forwarder

import (
	"context"
	"encoding/hex"
	"errors"
	"io"
	"strings"
	"time"

	"connectrpc.com/connect"
	"github.com/google/uuid"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	"cursor/internal/backend/agent/protocol"
	"cursor/internal/safego"
)

func (service *Service) unsubscribeRun(requestID, subscriberID string) {
	remaining := service.broker.Unsubscribe(requestID, subscriberID)
	service.debug.LogRunSSE(context.Background(), requestID, "", "unsubscribe_state", service.runSSEStateDebugFields(requestID))
	service.debug.LogRunSSE(context.Background(), requestID, "", "unsubscribe", map[string]any{
		"subscriber_id": subscriberID, "remaining_subscribers": remaining,
	})
	// 轮询切片之间和网络重连时可能短暂无订阅者，沿用原有孤儿请求宽限期。
	if remaining == 0 && !service.scheduleOrphanCancelActor(requestID, "[canceled] agent client disconnected") {
		service.broker.RemoveIfIdle(requestID)
	}
}

// Run 在同一个 HTTP/2 请求上收发 Agent 消息。工具结果可在回复流尚未结束时到达。
func (service *Service) run(ctx context.Context, stream *connect.BidiStream[agentv1.AgentClientMessage, agentv1.AgentServerMessage]) error {
	first, err := stream.Receive()
	if err != nil {
		if errors.Is(err, io.EOF) {
			return connect.NewError(connect.CodeInvalidArgument, errors.New("缺少首条 Agent 消息"))
		}
		return err
	}
	if first.GetRunRequest() == nil && first.GetPrewarmRequest() == nil {
		return connect.NewError(connect.CodeInvalidArgument, errors.New("首条消息必须是运行或预热请求"))
	}
	headers := stream.RequestHeader()
	requestID := strings.TrimSpace(headers.Get("X-Request-Id"))
	if requestID == "" {
		requestID = uuid.NewString()
	}
	service.rememberChildParentLink(requestID, headers)
	accept := func(ctx context.Context, seq int64, msg *agentv1.AgentClientMessage) error {
		return service.acceptAgentInput(ctx, requestID, seq, msg, protocol.DetectClientMessageKind(msg), "")
	}
	if err := accept(ctx, 0, first); err != nil {
		return err
	}
	ctx, cancel := context.WithCancelCause(ctx)
	defer cancel(nil)
	// Connect 在处理器返回时关闭上行流。客户端先关闭写端时仍需把剩余回复发完。
	safego.GoWithPanicHandler("agent:run-input", func() {
		for seq := int64(1); ; seq++ {
			msg, err := stream.Receive()
			if ctx.Err() != nil || errors.Is(err, io.EOF) {
				return
			}
			if err != nil {
				cancel(err)
				return
			}
			if err := accept(ctx, seq, msg); err != nil {
				cancel(err)
				return
			}
		}
	}, func(err error) { cancel(connect.NewError(connect.CodeInternal, err)) })
	stream.ResponseHeader().Set("X-Cursor-Agent-Transport-Mode", "http2")
	err = service.streamRun(ctx, requestID, stream.Send)
	if cause := context.Cause(ctx); cause != nil {
		return cause
	}
	return err
}

// 游标包含终态事件，序号只统计真正发给客户端的消息。状态跟随活动流一起回收。
type runPollState struct {
	busy   bool
	cursor int
	seq    int64
}

func (service *Service) runPoll(ctx context.Context, req *connect.Request[agentv1.BidiPollRequest], out *connect.ServerStream[agentv1.BidiPollResponse]) error {
	id := strings.TrimSpace(req.Msg.GetRequestId().GetRequestId())
	if id == "" {
		return connect.NewError(connect.CodeInvalidArgument, errors.New("缺少 request_id"))
	}
	service.rememberChildParentLink(id, req.Header())
	subscriber, signal, start, err := service.broker.Subscribe(id)
	if err != nil {
		return connect.NewError(connect.CodeInvalidArgument, err)
	}
	defer service.unsubscribeRun(id, subscriber)
	active, ok := service.broker.Get(id)
	if !ok {
		return connect.NewError(connect.CodeUnavailable, errStreamNotActive)
	}
	active.mu.Lock()
	if active.poll.busy {
		active.mu.Unlock()
		return connect.NewError(connect.CodeAlreadyExists, errors.New("同一请求已有轮询在进行"))
	}
	pos := active.poll
	if req.Msg.GetStartRequest() {
		pos = runPollState{cursor: start}
	} else if pos.cursor < start {
		pos.cursor = start
	}
	active.poll.busy = true
	active.mu.Unlock()
	defer func() {
		active.mu.Lock()
		active.poll = pos
		active.mu.Unlock()
	}()
	out.ResponseHeader().Set("X-Cursor-Agent-Transport-Mode", "http1_poll")
	send := func(msg *agentv1.AgentServerMessage) error {
		wire, err := proto.Marshal(msg)
		if err != nil {
			return connect.NewError(connect.CodeInternal, err)
		}
		if err := out.Send(&agentv1.BidiPollResponse{Seqno: pos.seq, Data: hex.EncodeToString(wire)}); err != nil {
			return err
		}
		pos.seq++
		return nil
	}
	timer := time.NewTimer(2 * time.Second)
	defer timer.Stop()
	for {
		events, err := service.broker.ReadFromCursor(id, pos.cursor)
		if err != nil {
			return connect.NewError(connect.CodeUnavailable, err)
		}
		if len(events) == 0 {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-timer.C:
				// 连续空响应会使客户端指数退避。尚未收到上行的占位流可能被回收，不消耗序号。
				if pos.seq == 0 {
					return nil
				}
				return send(buildHeartbeatMessage())
			case <-signal:
				continue
			}
		}
		for _, event := range events {
			if event.Message != nil {
				if err := send(event.Message); err != nil {
					return err
				}
			}
			if event.End {
				if err := buildTerminalStreamError(event); err != nil {
					return err
				}
				if !service.waitForRunSSEContinuation(ctx, id, pos.cursor+1, signal, 500*time.Millisecond) {
					return out.Send(&agentv1.BidiPollResponse{Seqno: pos.seq, Eof: proto.Bool(true)})
				}
			}
			pos.cursor++
		}
		return nil
	}
}
