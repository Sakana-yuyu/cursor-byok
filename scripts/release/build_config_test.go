package main

import (
	"bytes"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"text/template"

	"gopkg.in/yaml.v3"
)

type darwinCompileTask struct {
	Env  map[string]string `yaml:"env"`
	Vars map[string]string `yaml:"vars"`
	Cmds []string          `yaml:"cmds"`
}

func loadDarwinCompileTask(t *testing.T) darwinCompileTask {
	t.Helper()
	data, err := os.ReadFile(filepath.Join("..", "..", "build", "darwin", "Taskfile.yml"))
	if err != nil {
		t.Fatal(err)
	}
	// Other tasks contain structured commands; inspect only the compile task.
	var document struct {
		Tasks map[string]yaml.Node `yaml:"tasks"`
	}
	if err := yaml.Unmarshal(data, &document); err != nil {
		t.Fatal(err)
	}
	var compile darwinCompileTask
	node := document.Tasks["build:native"]
	if err := node.Decode(&compile); err != nil {
		t.Fatal(err)
	}
	return compile
}

func TestDarwinCompileKeepsGeneratorsOnHostArchitecture(t *testing.T) {
	compile := loadDarwinCompileTask(t)
	if len(compile.Env) != 0 {
		t.Fatal("target environment leaks into native generator dependencies")
	}
	if len(compile.Cmds) != 2 {
		t.Fatal("compile must be followed by an architecture check")
	}
	for _, host := range []string{"amd64", "arm64"} {
		for _, target := range []string{"amd64", "arm64", ""} {
			t.Run(host+"_to_"+target, func(t *testing.T) {
				values := map[string]string{"ARCH": target, "BUILD_FLAGS": "-tags production", "OUTPUT": "bin/test-app"}
				render := func(source string) string {
					t.Helper()
					parsed, err := template.New("task").Funcs(template.FuncMap{
						"ARCH": func() string { return host },
						"default": func(fallback, value string) string {
							if value == "" {
								return fallback
							}
							return value
						},
					}).Parse(source)
					if err != nil {
						t.Fatal(err)
					}
					var output bytes.Buffer
					if err := parsed.Execute(&output, values); err != nil {
						t.Fatal(err)
					}
					return output.String()
				}
				values["CLANG_ARCH"] = render(compile.Vars["CLANG_ARCH"])
				values["MIN_MACOS"] = render(compile.Vars["MIN_MACOS"])
				effectiveTarget := target
				if effectiveTarget == "" {
					effectiveTarget = host
				}
				clangArch, minVersion := "x86_64", "10.15"
				if effectiveTarget == "arm64" {
					clangArch, minVersion = "arm64", "11.0"
				}
				command := render(compile.Cmds[0])
				for _, expected := range []string{
					"GOOS=darwin GOARCH=" + effectiveTarget + " CGO_ENABLED=1",
					`CGO_CFLAGS="-arch ` + clangArch + " -mmacosx-version-min=" + minVersion + `"`,
					`CGO_LDFLAGS="-arch ` + clangArch + " -mmacosx-version-min=" + minVersion + `"`,
					"MACOSX_DEPLOYMENT_TARGET=" + minVersion,
					`go build -tags production -o "bin/test-app"`,
				} {
					if !strings.Contains(command, expected) {
						t.Fatalf("missing %q in compile command %q", expected, command)
					}
				}
				if got := render(compile.Cmds[1]); got != `lipo "bin/test-app" -verify_arch `+clangArch {
					t.Fatalf("wrong architecture verification: %s", got)
				}
			})
		}
	}
}

// TestDarwinArchitectureVerification executes the Taskfile command with Apple's
// parser: checking only a rendered string cannot validate variable-arity flags.
func TestDarwinArchitectureVerification(t *testing.T) {
	if runtime.GOOS != "darwin" {
		t.Skip("requires Apple's clang and lipo; executed by the native macOS CI gate")
	}
	compile := loadDarwinCompileTask(t)
	if len(compile.Cmds) != 2 {
		t.Fatal("missing architecture verification command")
	}
	parsed, err := template.New("verify").Parse(compile.Cmds[1])
	if err != nil {
		t.Fatal(err)
	}
	for _, arch := range []string{"x86_64", "arm64"} {
		t.Run(arch, func(t *testing.T) {
			object := filepath.Join(t.TempDir(), "test object.o")
			clang := exec.Command("xcrun", "clang", "-arch", arch, "-x", "c", "-c", "-o", object, "-")
			clang.Stdin = strings.NewReader("int release_architecture_probe;\n")
			if output, err := clang.CombinedOutput(); err != nil {
				t.Fatalf("create %s Mach-O object: %v\n%s", arch, err, output)
			}
			verify := func(path, expectedArch string) ([]byte, error) {
				t.Helper()
				var command bytes.Buffer
				if err := parsed.Execute(&command, map[string]string{"OUTPUT": path, "CLANG_ARCH": expectedArch}); err != nil {
					t.Fatal(err)
				}
				return exec.Command("/bin/sh", "-c", command.String()).CombinedOutput()
			}
			if output, err := verify(object, arch); err != nil {
				t.Fatalf("verification rejected matching architecture: %v\n%s", err, output)
			}
			wrongArch := "arm64"
			if arch == wrongArch {
				wrongArch = "x86_64"
			}
			if output, err := verify(object, wrongArch); err == nil {
				t.Fatalf("verification accepted wrong architecture %s: %s", wrongArch, output)
			}
			if _, err := verify(object+".missing", arch); err == nil {
				t.Fatal("verification accepted a missing artifact")
			}
		})
	}
}

func TestWindowsX32InstallerUsesUTF8(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", "build", "windows", "Taskfile.yml"))
	if err != nil {
		t.Fatal(err)
	}
	// Unicode true 控制安装程序的输出，不能保证无 BOM 的源文件按 UTF-8 读取。
	commands := 0
	for _, line := range strings.Split(string(data), "\n") {
		line = strings.TrimSpace(line)
		if !strings.HasPrefix(line, "makensis ") || !strings.HasSuffix(line, " project-386.nsi") {
			continue
		}
		commands++
		if !strings.Contains(line, " -INPUTCHARSET UTF8 ") {
			t.Errorf("32 位安装脚本未指定 UTF-8 输入编码，中文产品名可能乱码：%s", line)
		}
	}
	if commands != 2 {
		t.Fatalf("应当同时检查 Windows 和其他构建主机的 32 位打包命令，实际找到 %d 条", commands)
	}
}

func TestRustWindowsReleaseAssets(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", ".github", "workflows", "build.yml"))
	if err != nil {
		t.Fatal(err)
	}
	var workflow struct {
		Jobs map[string]struct {
			Steps []struct {
				If   string            `yaml:"if"`
				Run  string            `yaml:"run"`
				Uses string            `yaml:"uses"`
				With map[string]string `yaml:"with"`
			} `yaml:"steps"`
		} `yaml:"jobs"`
	}
	if err := yaml.Unmarshal(data, &workflow); err != nil {
		t.Fatal(err)
	}
	var built, uploaded, published bool
	for _, step := range workflow.Jobs["build"].Steps {
		if strings.Contains(step.Run, "scripts/release/build-rust-windows.ps1") {
			built = strings.Contains(step.If, "matrix.target == 'windows'") && strings.Contains(step.If, "refs/tags/v")
		}
		if strings.HasPrefix(step.Uses, "actions/upload-artifact@") && step.With["name"] == "rust-windows-x64" {
			uploaded = strings.Contains(step.With["path"], "-rust-windows-x64.exe") && step.With["if-no-files-found"] == "error"
		}
	}
	uploadsOnCreate := false
	for _, step := range workflow.Jobs["release"].Steps {
		for _, line := range strings.Split(step.Run, "\n") {
			if strings.HasPrefix(strings.TrimSpace(line), "gh release create ") {
				uploadsOnCreate = strings.Contains(line, "--verify-tag") && strings.Contains(line, "publish/*")
			}
		}
		if strings.Contains(step.Run, "./scripts/release manifest") {
			published = strings.Contains(step.Run, "cursor-byok-${VERSION}-rust-windows-x64.exe") &&
				strings.Contains(step.Run, ".sha256") && strings.Contains(step.Run, "sha256sum")
		}
	}
	if !uploadsOnCreate {
		t.Fatal("新版本需在创建时附上全部文件，避免客户端读到无更新清单的发布页")
	}
	if !built || !uploaded || !published {
		t.Fatalf("Rust 独立包发布缺少环节，构建=%t，上传=%t，核验并发布=%t", built, uploaded, published)
	}
	for _, asset := range releaseAssets {
		if strings.Contains(asset.platform, "rust") || asset.suffix == ".exe" {
			t.Fatalf("原版自动更新清单不能选择独立程序 %s", asset.platform)
		}
	}
}

func TestMacOSReleaseChecksBothTargetsOnOneHost(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", ".github", "workflows", "build.yml"))
	if err != nil {
		t.Fatal(err)
	}
	var workflow struct {
		Jobs map[string]struct {
			Needs  yaml.Node `yaml:"needs"`
			RunsOn string    `yaml:"runs-on"`
			Steps  []struct {
				Run, If, Uses string
				With          map[string]string `yaml:"with"`
			} `yaml:"steps"`
		} `yaml:"jobs"`
	}
	if err := yaml.Unmarshal(data, &workflow); err != nil {
		t.Fatal(err)
	}
	script := workflow.Jobs["resolve-matrix"].Steps[0].Run
	matched := 0
	for _, line := range strings.Split(script, "\n") {
		line = strings.TrimSpace(line)
		if !strings.HasPrefix(line, "MATRIX='") {
			continue
		}
		var matrix struct {
			Include []struct {
				Target      string `json:"target"`
				Runner      string `json:"runner"`
				ProtocAsset string `json:"protoc_asset"`
			} `json:"include"`
		}
		if err := json.Unmarshal([]byte(strings.TrimSuffix(strings.TrimPrefix(line, "MATRIX='"), "'")), &matrix); err != nil {
			t.Fatal(err)
		}
		for _, entry := range matrix.Include {
			if !strings.HasPrefix(entry.Target, "darwin-") {
				continue
			}
			matched++
			if entry.Target != "darwin-both" || entry.Runner != "macos-26" || entry.ProtocAsset != "protoc-29.3-osx-universal_binary.zip" {
				t.Errorf("两种目标共用 macOS 26 机器和通用 protoc，实际 %+v", entry)
			}
		}
	}
	if matched != 1 {
		t.Fatalf("一次完整构建只能申请一台 Mac，实际 %d", matched)
	}
	build := workflow.Jobs["build"]
	var deps []string
	if err := build.Needs.Decode(&deps); err != nil || strings.Join(deps, ",") != "resolve-matrix,verify" {
		t.Fatalf("构建应依赖矩阵与验证，不能被单独的 Mac 作业阻塞，实际 %v", deps)
	}
	if !strings.Contains(build.RunsOn, "github.run_attempt > 1") || !strings.Contains(build.RunsOn, "macos-26-intel") {
		t.Fatal("手动重跑 Mac 作业时应支持更换宿主")
	}
	checked, packaged := false, false
	uploads := map[string]int{}
	for _, step := range build.Steps {
		if strings.Contains(step.Run, "TestDarwinArchitectureVerification") && step.If == "startsWith(matrix.target, 'darwin-')" {
			checked = true
		}
		if strings.Contains(step.Run, "build:darwin:") {
			if !checked {
				t.Fatal("打包前缺失原生架构校验")
			}
			packaged = strings.Contains(step.Run, "for ARCH_NAME in amd64 arm64; do") &&
				strings.Contains(step.Run, "release:build:macos:${ARCH_NAME}") &&
				strings.Contains(step.Run, "macos-${ARCH_NAME/amd64/x64}")
		}
		name := step.With["name"]
		if (name == "macos-x64" || name == "macos-arm64") && strings.HasPrefix(step.Uses, "actions/upload-artifact@") {
			expected := "bin/" + name + ".dmg\nbin/release/*/*-" + name + ".tar.gz"
			if !packaged || step.With["if-no-files-found"] != "error" || strings.TrimSpace(step.With["path"]) != expected {
				t.Fatalf("未将 %s 的镜像和更新包单独完整上传", name)
			}
			uploads[name]++
		}
	}
	if uploads["macos-arm64"] != 1 || uploads["macos-x64"] != 1 {
		t.Fatalf("两种架构应各有一份独立归档，实际 %v", uploads)
	}
}

func TestReleaseUsesOnlyVerifiedBuild(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", ".github", "workflows", "build.yml"))
	if err != nil {
		t.Fatal(err)
	}
	var workflow struct {
		Jobs map[string]struct {
			If    string `yaml:"if"`
			Steps []struct {
				Uses string            `yaml:"uses"`
				With map[string]string `yaml:"with"`
			} `yaml:"steps"`
		} `yaml:"jobs"`
	}
	if err := yaml.Unmarshal(data, &workflow); err != nil {
		t.Fatal(err)
	}
	source := "needs.resolve-matrix.outputs.source_run"
	for _, job := range []string{"verify", "build"} {
		if !strings.Contains(workflow.Jobs[job].If, source+" == ''") {
			t.Fatalf("已有通过检查的同提交构建时不应重复调度 %s", job)
		}
	}
	release := workflow.Jobs["release"]
	for _, guard := range []string{
		"!cancelled()", "refs/tags/v", "needs.resolve-matrix.result == 'success'",
		"needs.build.result == 'success'", source + " != ''", "needs.build.result == 'skipped'",
		"needs.resolve-matrix.outputs.source_ids != ''",
	} {
		if !strings.Contains(release.If, guard) {
			t.Fatalf("发布缺少条件 %q", guard)
		}
	}
	for _, step := range release.Steps {
		if strings.HasPrefix(step.Uses, "actions/download-artifact@") {
			if step.With["digest-mismatch"] != "error" || !strings.Contains(step.With["run-id"], source+" || github.run_id") ||
				!strings.Contains(step.With["artifact-ids"], "needs.resolve-matrix.outputs.source_ids") {
				t.Fatal("下载时必须限定已核对的任务和附件，摘要不匹配时中止")
			}
			return
		}
	}
	t.Fatal("未找到发布下载步骤")
}
