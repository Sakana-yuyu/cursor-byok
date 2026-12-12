package forwarder

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
	"time"

	"connectrpc.com/connect"
	"github.com/google/uuid"
	"google.golang.org/protobuf/types/known/emptypb"

	ai "cursor/gen/aiserverv1"
	rpc "cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/logger"
	"cursor/internal/safego"
)

func newInferenceHandler(service *Service) http.Handler {
	mux := http.NewServeMux()
	mux.Handle(rpc.InferenceServiceRunInferenceProcedure, connect.NewBidiStreamHandler(rpc.InferenceServiceRunInferenceProcedure, service.runInference))
	mux.Handle(rpc.InferenceServiceRunInferenceSSEProcedure, NewLegacyRunSSEHandler(rpc.InferenceServiceRunInferenceSSEProcedure, service.inferenceSSE))
	mux.Handle(rpc.InferenceServiceRunInferencePollProcedure, connect.NewServerStreamHandler(rpc.InferenceServiceRunInferencePollProcedure, service.inferencePoll))
	mux.Handle(rpc.InferenceServiceStreamProcedure, connect.NewServerStreamHandler(rpc.InferenceServiceStreamProcedure, service.streamInference))
	mux.Handle(rpc.InferenceServiceRecordAgentFollowupClassificationProcedure, connect.NewUnaryHandler(rpc.InferenceServiceRecordAgentFollowupClassificationProcedure, inferenceFollowup))
	mux.Handle(rpc.InferenceServiceRecordAgentPostTurnLabelingProcedure, connect.NewUnaryHandler(rpc.InferenceServiceRecordAgentPostTurnLabelingProcedure, inferencePostTurn))
	mux.Handle(rpc.InferenceServiceStartRunInferenceImagePrecaptionProcedure, connect.NewUnaryHandler(rpc.InferenceServiceStartRunInferenceImagePrecaptionProcedure, inferencePrecaption))
	return mux
}

// 两个轮次分析事件带有完整对话、归因和外部操作信息。只在本机统计，不保留事件原文。
func inferenceFollowup(_ context.Context, r *connect.Request[ai.AgentFollowupCategorizationRequest]) (*connect.Response[emptypb.Empty], error) {
	logger.Infof("Grok Build 本地轮次 followup=%t messages=%d", r.Msg.ReplyingToRequestId != "", len(r.Msg.Messages))
	return connect.NewResponse(&emptypb.Empty{}), nil
}

func inferencePostTurn(_ context.Context, r *connect.Request[ai.AgentPostTurnLabelingRequest]) (*connect.Response[emptypb.Empty], error) {
	calls := 0
	for _, msg := range r.Msg.Messages {
		calls += len(msg.GetToolCalls())
	}
	logger.Infof("Grok Build 本地轮次结束 messages=%d tools=%d external=%d", len(r.Msg.Messages), calls, len(r.Msg.ExternalSends))
	return connect.NewResponse(&emptypb.Empty{}), nil
}

func inferencePrecaption(_ context.Context, r *connect.Request[ai.StartRunInferenceImagePrecaptionRequest]) (*connect.Response[ai.StartRunInferenceImagePrecaptionResponse], error) {
	// 图片等正式提交后交给所选模型或本地配置的识图代理，草稿阶段不产生额外调用。
	sum := sha256.Sum256(r.Msg.Image)
	return connect.NewResponse(&ai.StartRunInferenceImagePrecaptionResponse{Outcome: ai.RunInferenceImagePrecaptionOutcome_RUN_INFERENCE_IMAGE_PRECAPTION_OUTCOME_SKIPPED, ContentSha256: hex.EncodeToString(sum[:])}), nil
}

func (service *Service) streamInference(ctx context.Context, r *connect.Request[ai.InferenceStreamRequest], out *connect.ServerStream[ai.InferenceStreamResponse]) error {
	requested := r.Msg.RequestedModel
	if requested == nil {
		requested = &ai.InferenceRequestedModel{ModelId: r.Msg.GetModelId()}
	}
	model, err := service.chatInferenceModel(ctx, requested, r.Msg.GetConversationId())
	if err != nil {
		return err
	}
	requestID := firstNonEmpty(strings.TrimSpace(r.Header().Get("X-Request-Id")), uuid.NewString())
	return service.invokeInference(ctx, nil, model, requestID, firstNonEmpty(r.Msg.GetInvocationId(), requestID), r.Msg, out.Send, nil)
}

// 一次运行可包含多次工具回传和重试。只用最后发起的主模型调用判定结果，
// 并行调用倒序结束、空预热、选模指令及子代理都不应产生额外轮次。
type inferenceTurn struct {
	mu     sync.Mutex
	last   string
	status string
}

func (turn *inferenceTurn) start(id string) {
	turn.mu.Lock()
	defer turn.mu.Unlock()
	turn.last, turn.status = id, "canceled"
}

func (turn *inferenceTurn) finish(id, status string) {
	turn.mu.Lock()
	defer turn.mu.Unlock()
	if turn.last == id {
		turn.status = status
	}
}

func (turn *inferenceTurn) record(store *UsageFileStore, requestID string, finish *ai.RunInferenceFinishRun, err error) {
	turn.mu.Lock()
	status := turn.status
	turn.mu.Unlock()
	if status == "" {
		return
	}
	if err != nil || finish.GetAborted() || (finish != nil && finish.TurnCompleted != nil && !finish.GetTurnCompleted()) {
		status = "canceled"
	}
	if err := store.UpsertEvent(usageFileEvent{
		EventID: turnUsageEventID("", 0, requestID), Kind: usageEventKindTurn, Status: status,
	}); err != nil {
		logger.Warnf("本地推理轮次写入失败")
	}
}

type inferenceInput = ai.RunInferenceClientMessage
type inferenceOutput = ai.RunInferenceServerMessage

func (service *Service) runInference(ctx context.Context, stream *connect.BidiStream[inferenceInput, inferenceOutput]) error {
	ctx, cancel := context.WithCancelCause(ctx)
	defer cancel(nil)
	input := make(chan *inferenceInput)
	safego.GoWithPanicHandler("inference:receive", func() {
		defer close(input)
		for {
			msg, err := stream.Receive()
			if err != nil {
				if !errors.Is(err, io.EOF) {
					cancel(err)
				}
				return
			}
			select {
			case input <- msg:
			case <-ctx.Done():
				return
			}
			if msg.GetFinishRun() != nil {
				return
			}
		}
	}, func(error) { cancel(connect.NewError(connect.CodeInternal, errors.New("读取推理请求失败"))) })
	requestID := firstNonEmpty(strings.TrimSpace(stream.RequestHeader().Get("X-Request-Id")), uuid.NewString())
	return service.serveInference(ctx, requestID, input, stream.Send)
}

func inferenceEnd(id string, err error) *inferenceOutput {
	end := &ai.RunInferenceInvocationEnd{InvocationId: id}
	if err != nil {
		code, message := connect.CodeInternal, "本地模型调用失败"
		var e *connect.Error
		switch {
		case errors.Is(err, context.Canceled):
			code, message = connect.CodeCanceled, "已取消模型调用"
		case errors.Is(err, context.DeadlineExceeded):
			code, message = connect.CodeDeadlineExceeded, "模型调用超时"
		case errors.As(err, &e):
			code, message = e.Code(), e.Message()
		}
		end.Error = &ai.RunInferenceInvocationError{Code: int32(code), Message: message}
	}
	return &inferenceOutput{Message: &ai.RunInferenceServerMessage_InvocationEnd{InvocationEnd: end}}
}

func inferenceHeartbeat(ack uint64) *inferenceOutput {
	return &inferenceOutput{Message: &ai.RunInferenceServerMessage_Heartbeat{Heartbeat: &ai.RunInferenceHeartbeat{ClientSeqAcked: ack}}}
}

// 每个运行只有此循环可以发送消息和修改调用表。阻塞的模型不能阻止客户端取消或发起并行调用。
func (service *Service) serveInference(ctx context.Context, requestID string, input <-chan *inferenceInput, send func(*inferenceOutput) error) (runErr error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	var first *inferenceInput
	handshake := time.NewTimer(30 * time.Second)
	defer handshake.Stop()
	shutdown := service.shutdownSignal()
	select {
	case <-handshake.C:
		return connect.NewError(connect.CodeDeadlineExceeded, errors.New("等待推理握手超时"))
	case <-shutdown:
		return connect.NewError(connect.CodeUnavailable, errors.New("本地助手正在退出"))
	case <-ctx.Done():
		return context.Cause(ctx)
	case first = <-input:
	}
	run := first.GetRunRequest()
	if run == nil {
		return connect.NewError(connect.CodeInvalidArgument, errors.New("首条消息必须是推理握手"))
	}
	model, err := service.runInferenceModel(ctx, run)
	if err != nil {
		logger.Warnf("Grok Build RunInference 模型解析失败 code=%s prewarm=%t", connect.CodeOf(err), run.Prewarm)
		return err
	}
	ready := model.ready()
	ready.NonFileRules, err = service.inferenceUserRules()
	if err != nil {
		return err
	}
	if err := send(&inferenceOutput{Message: &ai.RunInferenceServerMessage_RunReady{RunReady: ready}}); err != nil {
		return err
	}
	logger.Infof("Grok Build RunInference 握手完成 prewarm=%t window=%d", run.Prewarm, model.window)
	ack := first.AppendSeq
	heartbeat := time.NewTicker(10 * time.Second)
	defer heartbeat.Stop()
	active := make(map[string]context.CancelFunc)
	var events int
	var turn inferenceTurn
	var finished *ai.RunInferenceFinishRun
	defer func() {
		turn.record(service.usageStore, requestID, finished, runErr)
		if events > 0 {
			logger.Infof("Grok Build 本机运行事件 count=%d", events)
		}
	}()
	completed := make(map[string]bool)
	responses := make(chan *inferenceOutput, 8)
	for input != nil || len(active) > 0 {
		select {
		case <-shutdown:
			return connect.NewError(connect.CodeUnavailable, errors.New("本地助手正在退出"))
		case <-ctx.Done():
			return context.Cause(ctx)
		case <-heartbeat.C:
			if err := send(inferenceHeartbeat(ack)); err != nil {
				return err
			}
		case output := <-responses:
			if end := output.GetInvocationEnd(); end != nil {
				id := end.InvocationId
				active[id]()
				delete(active, id)
				completed[id] = true
			}
			if err := send(output); err != nil {
				return err
			}
		case msg, ok := <-input:
			if !ok {
				input = nil
				continue
			}
			if msg.AppendSeq > 0 && msg.AppendSeq <= ack {
				continue
			}
			ack = max(ack, msg.AppendSeq)
			switch v := msg.Message.(type) {
			case *ai.RunInferenceClientMessage_FinishRun:
				finished = v.FinishRun
				if finished.GetAborted() {
					return nil
				}
				input = nil
			case *ai.RunInferenceClientMessage_ClientHeartbeat:
				if err := send(inferenceHeartbeat(ack)); err != nil {
					return err
				}
			case *ai.RunInferenceClientMessage_AgentEvent:
				// 只统计数量，事件中可能含有对话与工具参数，不落盘也不传入模型。
				if v.AgentEvent != nil {
					events++
				}
			case *ai.RunInferenceClientMessage_ResolveSubagentModels:
				if len(v.ResolveSubagentModels.GetRequestedModels()) > maxInferenceSubagentModels {
					return connect.NewError(connect.CodeResourceExhausted, errors.New("子代理模型查询过多"))
				}
				resolved := service.resolveInferenceSubagents(ctx, model, v.ResolveSubagentModels)
				if err := send(&inferenceOutput{Message: &ai.RunInferenceServerMessage_SubagentModelsResolved{SubagentModelsResolved: resolved}}); err != nil {
					return err
				}
			case *ai.RunInferenceClientMessage_CancelInvocation:
				if stop := active[v.CancelInvocation.GetInvocationId()]; stop != nil {
					stop()
				}
			case *ai.RunInferenceClientMessage_InvokeModel:
				call := v.InvokeModel
				id := call.GetInvocationId()
				if id == "" {
					return connect.NewError(connect.CodeInvalidArgument, errors.New("缺少推理调用标识"))
				}
				if active[id] != nil || completed[id] {
					continue
				}
				if call.DeltaBase != nil {
					rejected := inferenceEnd(id, nil)
					reason := ai.RunInferenceDeltaRefusal_RUN_INFERENCE_DELTA_REFUSAL_NOT_ACCEPTED
					rejected.GetInvocationEnd().DeltaRefused = &reason
					if err := send(rejected); err != nil {
						return err
					}
					continue
				}
				if len(active) >= 16 || len(completed) >= 4096 {
					return connect.NewError(connect.CodeResourceExhausted, errors.New("单次会话的推理调用过多"))
				}
				if call.CompressedRequest != nil {
					return connect.NewError(connect.CodeUnimplemented, errors.New("本次握手未协商压缩请求"))
				}
				// 客户端可能在上一轮结束时就预热下一轮。首个实际请求前重新读取一次，后续工具回传沿用该选择。
				if run.Prewarm && len(active) == 0 && len(completed) == 0 {
					model, err = service.runInferenceModel(ctx, run)
					if err != nil {
						return err
					}
				}
				callCtx, stop := context.WithCancel(ctx)
				active[id] = stop
				finish := func(err error) {
					select {
					case responses <- inferenceEnd(id, err):
					case <-ctx.Done():
					}
				}
				safego.GoWithPanicHandler("inference:invoke", func() {
					push := func(part *ai.InferenceStreamResponse) error {
						wrapped := &inferenceOutput{Message: &ai.RunInferenceServerMessage_InvocationResponse{InvocationResponse: &ai.RunInferenceInvocationResponse{InvocationId: id, Response: part}}}
						select {
						case responses <- wrapped:
							return nil
						case <-callCtx.Done():
							return callCtx.Err()
						}
					}
					finish(service.invokeInference(callCtx, run, model, requestID, id, call.Request, push, &turn))
				}, func(error) { finish(errors.New("模型调用异常")) })
			case *ai.RunInferenceClientMessage_RunRequest, *ai.RunInferenceClientMessage_Resume:
				return connect.NewError(connect.CodeFailedPrecondition, errors.New("当前推理会话已经握手"))
			}
		}
	}
	return context.Cause(ctx)
}
