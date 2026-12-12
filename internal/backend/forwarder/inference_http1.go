package forwarder

import (
	"context"
	"encoding/hex"
	"errors"
	"strings"
	"sync"
	"time"
	"unicode"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/backend/agent/protocol"
	"cursor/internal/safego"
)

// HTTP/1.1 的上传与下行分属不同请求，任意一侧均可先到。只有下行连接就绪才允许执行推理。
type inferenceSessions struct {
	mu     sync.Mutex
	runs   map[string]*inferenceSession
	closed bool
}

type inferenceSession struct {
	ctx     context.Context
	cancel  context.CancelFunc
	timer   *time.Timer
	expires time.Time
	input   chan *inferenceInput
	output  chan *inferenceOutput
	write   sync.Mutex
	next    int64
	pending map[int64]*inferenceInput
	read    sync.Mutex
	started bool
	seq     int64
	err     error
}

const inferenceSessionIdle = time.Minute

func (sessions *inferenceSessions) get(id string, create bool) (*inferenceSession, error) {
	if strings.TrimSpace(id) == "" {
		return nil, connect.NewError(connect.CodeInvalidArgument, errors.New("缺少 request_id"))
	}
	sessions.mu.Lock()
	defer sessions.mu.Unlock()
	if sessions.closed {
		return nil, connect.NewError(connect.CodeUnavailable, errors.New("本地助手已停止"))
	}
	if s := sessions.runs[id]; s != nil || !create {
		return s, nil
	}
	if len(sessions.runs) >= 128 {
		return nil, connect.NewError(connect.CodeResourceExhausted, errors.New("并行推理会话过多"))
	}
	if sessions.runs == nil {
		sessions.runs = make(map[string]*inferenceSession)
	}
	ctx, cancel := context.WithCancel(context.Background())
	s := &inferenceSession{ctx: ctx, cancel: cancel, input: make(chan *inferenceInput, 4), output: make(chan *inferenceOutput, 16), expires: time.Now().Add(inferenceSessionIdle)}
	sessions.runs[id] = s
	s.timer = time.AfterFunc(inferenceSessionIdle, func() {
		sessions.mu.Lock()
		defer sessions.mu.Unlock()
		if sessions.runs[id] != s || s.expires.IsZero() {
			return
		}
		if remaining := time.Until(s.expires); remaining > 0 {
			s.timer.Reset(remaining)
			return
		}
		delete(sessions.runs, id)
		s.cancel()
	})
	return s, nil
}

func (sessions *inferenceSessions) release(id string, s *inferenceSession, keep bool) {
	sessions.mu.Lock()
	defer sessions.mu.Unlock()
	if sessions.runs[id] != s {
		return
	}
	if keep {
		s.expires = time.Now().Add(inferenceSessionIdle)
		s.timer.Reset(inferenceSessionIdle)
		return
	}
	delete(sessions.runs, id)
	s.timer.Stop()
	s.cancel()
}

func (sessions *inferenceSessions) shutdown() {
	sessions.mu.Lock()
	defer sessions.mu.Unlock()
	sessions.closed = true
	for _, s := range sessions.runs {
		s.timer.Stop()
		s.cancel()
	}
	clear(sessions.runs)
}

func (service *Service) appendInference(ctx context.Context, id string, r *ai.BidiAppendRequest) (bool, error) {
	sessions := &service.inferenceSessions
	s, err := sessions.get(id, false)
	if err != nil {
		return true, err
	}
	if s == nil && r.AppendSeqno != 0 {
		return false, nil
	}
	data, err := protocol.BidiAppendPayload(r.Data, r.DataBinary)
	if err != nil {
		return true, connect.NewError(connect.CodeInvalidArgument, err)
	}
	msg := new(inferenceInput)
	if err := proto.Unmarshal(data, msg); err != nil || msg.Message == nil {
		if s == nil {
			return false, nil
		}
		return true, connect.NewError(connect.CodeInvalidArgument, errors.New("无法解析推理消息"))
	}
	if s == nil {
		// 两种协议的首个字段都是 run_request。新版首字段是对话 ID，旧版是嵌套的会话状态。
		run := msg.GetRunRequest()
		if run.GetRequestedModel() == nil || run.GetConversationId() == "" || strings.IndexFunc(run.ConversationId, unicode.IsControl) >= 0 {
			return false, nil
		}
		s, err = sessions.get(id, true)
		if err != nil {
			return true, err
		}
	}
	return true, s.append(ctx, r.AppendSeqno, msg)
}

// 客户端将多个 append 并发提交，序号从零开始。只按顺序递交，重发相同序号不重复执行。
func (s *inferenceSession) append(ctx context.Context, n int64, msg *inferenceInput) error {
	s.write.Lock()
	defer s.write.Unlock()
	if n < 0 {
		return connect.NewError(connect.CodeInvalidArgument, errors.New("推理上传序号无效"))
	}
	if n < s.next {
		return nil
	}
	if n-s.next > 32 {
		return connect.NewError(connect.CodeOutOfRange, errors.New("推理消息序号间隔过大"))
	}
	if s.pending == nil {
		s.pending = make(map[int64]*inferenceInput)
	}
	if s.pending[n] == nil {
		s.pending[n] = msg
	}
	for s.pending[s.next] != nil {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-s.ctx.Done():
			return connect.NewError(connect.CodeCanceled, errors.New("推理会话已结束"))
		case s.input <- s.pending[s.next]:
			delete(s.pending, s.next)
			s.next++
		}
	}
	return nil
}

func (service *Service) subscribeInference(id string) (*inferenceSession, error) {
	sessions := &service.inferenceSessions
	s, err := sessions.get(id, true)
	if err != nil {
		return nil, err
	}
	if !s.read.TryLock() {
		return nil, connect.NewError(connect.CodeAlreadyExists, errors.New("当前会话已有下行连接"))
	}
	sessions.mu.Lock()
	s.timer.Stop()
	s.expires = time.Time{}
	sessions.mu.Unlock()
	if !s.started {
		s.started = true
		safego.GoWithPanicHandler("inference:http1", func() {
			s.err = service.serveInference(s.ctx, id, s.input, func(resp *inferenceOutput) error {
				select {
				case s.output <- resp:
					return nil
				case <-s.ctx.Done():
					return s.ctx.Err()
				}
			})
			close(s.output)
		}, func(error) {
			s.err = connect.NewError(connect.CodeInternal, errors.New("推理会话异常结束"))
			close(s.output)
		})
	}
	return s, nil
}

func (service *Service) inferenceSSE(ctx context.Context, r *connect.Request[ai.BidiRequestId], out *connect.ServerStream[inferenceOutput]) error {
	id := protocol.ReadBidiRequestID(r.Msg)
	s, err := service.subscribeInference(id)
	if err != nil {
		return err
	}
	defer s.read.Unlock()
	defer service.inferenceSessions.release(id, s, false)
	out.ResponseHeader().Set("X-Cursor-Agent-Transport-Mode", "http1_sse")
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-s.ctx.Done():
			return s.ctx.Err()
		case m, ok := <-s.output:
			if !ok {
				return s.err
			}
			if err := out.Send(m); err != nil {
				return err
			}
		}
	}
}

func (service *Service) inferencePoll(ctx context.Context, r *connect.Request[ai.BidiPollRequest], out *connect.ServerStream[ai.BidiPollResponse]) error {
	id := protocol.ReadBidiRequestID(r.Msg.RequestId)
	s, err := service.subscribeInference(id)
	if err != nil {
		return err
	}
	keep := false
	defer s.read.Unlock()
	defer func() { service.inferenceSessions.release(id, s, keep) }()
	out.ResponseHeader().Set("X-Cursor-Agent-Transport-Mode", "http1_poll")
	send := func(m *inferenceOutput) error {
		wire, err := proto.Marshal(m)
		if err != nil {
			return connect.NewError(connect.CodeInternal, err)
		}
		if err := out.Send(&ai.BidiPollResponse{Seqno: s.seq, Data: hex.EncodeToString(wire)}); err != nil {
			return err
		}
		s.seq++
		return nil
	}
	timer := time.NewTimer(2 * time.Second)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-s.ctx.Done():
			return s.ctx.Err()
		case <-timer.C:
			if s.seq != 0 {
				if err := send(inferenceHeartbeat(0)); err != nil {
					return err
				}
			}
			keep = true
			return nil
		case m, ok := <-s.output:
			if !ok {
				if s.err != nil {
					return s.err
				}
				return out.Send(&ai.BidiPollResponse{Seqno: s.seq, Eof: proto.Bool(true)})
			}
			if err := send(m); err != nil {
				return err
			}
			if len(s.output) == 0 {
				keep = true
				return nil
			}
		}
	}
}
