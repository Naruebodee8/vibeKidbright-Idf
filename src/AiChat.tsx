import { toolResultFailed, toolResultErrorMessage } from "./toolResult";
import { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { toast } from "./Toast";

interface Message {
    id: string;
    role: "user" | "assistant";
    content: string;
    toolCalls?: { name: string; result?: string; failed?: boolean; retryResolved?: boolean }[];
    generationCheck?: string;
}

interface ChatSession {
    id: string;
    title: string;
    messages: Message[];
    updatedAt: number;
}

function ApplyButton({ onApply, targetFile }: { onApply: () => void, targetFile?: string | null }) {
    const [applied, setApplied] = useState(false);

    const handleClick = () => {
        onApply();
        setApplied(true);
        setTimeout(() => setApplied(false), 2000);
    };

    if (applied) {
        return (
            <div className="bg-emerald-600 text-white px-2 py-0.5 rounded text-[8px] transition-all font-bold flex items-center gap-1">
                <svg className="w-2 h-2" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={3} d="M5 13l4 4L19 7" />
                </svg>
                APPLIED
            </div>
        );
    }

    return (
        <button
            onClick={handleClick}
            className="opacity-0 group-hover/code:opacity-100 text-white px-2 py-0.5 rounded text-[8px] transition-all font-bold"
            style={{ backgroundColor: 'var(--accent)' }}
        >
            {targetFile ? `APPLY TO ${targetFile}` : "APPLY"}
        </button>
    );
}


function AiChat({ selectedBoard = "kidbright32", projectDir, onInjectCode, onApplyToFile, sendApiRef, onOpenSimulator }: { selectedBoard?: "kidbright32" | "miuaiplus", projectDir: string, onOpenSimulator?: () => void, onInjectCode: (code: string) => void, onApplyToFile?: (filePath: string, code: string) => void, sendApiRef?: { current: ((text: string) => void) | null } }) {
    const [messages, setMessages] = useState<Message[]>([]);
    const [input, setInput] = useState("");
    const [isLoading, setIsLoading] = useState(false);
    const [streamingText, setStreamingText] = useState("");
    const streamingTextRef = useRef("");
    const [activeTools, setActiveTools] = useState<string[]>([]);
    const [showSettings, setShowSettings] = useState(false);
    const [showHistory, setShowHistory] = useState(false);
    const [activeModelBadge, setActiveModelBadge] = useState<string | null>(null);
    // Stores the full API-level conversation (including tool_calls + tool responses)
    // so that follow-up messages preserve the complete tool-call history.
    const [conversationHistory, setConversationHistory] = useState<any[]>([]);

    // Chat Sessions
    const [sessions, setSessions] = useState<ChatSession[]>([]);
    const [currentSessionId, setCurrentSessionId] = useState<string | null>(null);

    const [api_key, setApiKey] = useState("");
    const [apiKeyInput, setApiKeyInput] = useState("");
    const [baseUrl, setBaseUrl] = useState("https://api.openai.com/v1");
    const [baseUrlInput, setBaseUrlInput] = useState("https://api.openai.com/v1");
    const [provider, setProvider] = useState<"openai" | "local" | "openrouter" | "google">("openai");
    const [providerInput, setProviderInput] = useState<"openai" | "local" | "openrouter" | "google">("openai");
    const [modelInput, setModelInput] = useState("gpt-4.1");
    const [openrouterApiKey, setOpenrouterApiKey] = useState("");
    const [openrouterApiKeyInput, setOpenrouterApiKeyInput] = useState("");
    const [_openrouterModel, setOpenrouterModel] = useState("google/gemini-2.5-flash:free");
    const [openrouterModelInput, setOpenrouterModelInput] = useState("google/gemini-2.5-flash:free");
    const [googleApiKey, setGoogleApiKey] = useState("");
    const [googleApiKeyInput, setGoogleApiKeyInput] = useState("");
    const [_googleModel, setGoogleModel] = useState("gemini-2.5-flash");
    const [googleModelInput, setGoogleModelInput] = useState("gemini-2.5-flash");
    const [knowledgeFiles, setKnowledgeFiles] = useState<string[]>([]);
    const [isIndexing, setIsIndexing] = useState(false);
    const scrollRef = useRef<HTMLDivElement>(null);
    const inputRef = useRef<HTMLTextAreaElement>(null);

    // Auto-resize prompt textarea
    useEffect(() => {
        if (inputRef.current) {
            inputRef.current.style.height = 'auto';
            inputRef.current.style.height = `${inputRef.current.scrollHeight}px`;
        }
    }, [input]);

    useEffect(() => {
        // Load sessions from localStorage
        try {
            const saved = localStorage.getItem("vibe_chat_sessions");
            if (saved) {
                const parsed = JSON.parse(saved);
                setSessions(parsed);
                if (parsed.length > 0) {
                    const latest = parsed.sort((a: ChatSession, b: ChatSession) => b.updatedAt - a.updatedAt)[0];
                    setCurrentSessionId(latest.id);
                    setMessages(latest.messages);
                }
            }
        } catch (e) {
            console.error("Failed to load chat history:", e);
            toast("Could not load saved chat history.", "error");
        }

        // Load API key and model on mount
        invoke("get_api_key").then((key) => {
            const k = key as string;
            setApiKey(k);
            setApiKeyInput(k);
        });
        invoke("get_model").then((m) => {
            const mod = m as string;
            setModelInput(mod);
        });
        invoke("get_base_url").then((url) => {
            const u = url as string;
            setBaseUrl(u);
            setBaseUrlInput(u);
        });
        invoke("get_provider").then((p) => {
            const pr = p as "openai" | "local" | "openrouter" | "google";
            setProvider(pr);
            setProviderInput(pr);
        });
        invoke("get_openrouter_api_key").then((key) => {
            const k = key as string;
            setOpenrouterApiKey(k);
            setOpenrouterApiKeyInput(k);
        });
        invoke("get_openrouter_model").then((m) => {
            const mod = m as string;
            setOpenrouterModel(mod);
            setOpenrouterModelInput(mod);
        });
        invoke("get_google_api_key").then((key) => {
            const k = key as string;
            setGoogleApiKey(k);
            setGoogleApiKeyInput(k);
        });
        invoke("get_google_model").then((m) => {
            const mod = m as string;
            setGoogleModel(mod);
            setGoogleModelInput(mod);
        });
        // Listen for streaming events
        const unlistenActiveModel = listen("ai-active-model", (event) => {
            setActiveModelBadge(event.payload as string);
        });

        const unlistenDelta = listen("ai-chat-delta", (event) => {
            streamingTextRef.current += event.payload as string;
            setStreamingText(streamingTextRef.current);
        });

        const unlistenToolStart = listen("ai-chat-tool-start", (event) => {
            const data = JSON.parse(event.payload as string);
            setActiveTools((prev) => [...prev, data.name]);
        });

        const unlistenToolResult = listen("ai-chat-tool-result", (event) => {
            const data = JSON.parse(event.payload as string);
            setActiveTools((prev) => prev.filter((t) => t !== data.name));
            // Add tool info to current message
            setMessages((prev) => {
                const last = prev[prev.length - 1];
                if (last && last.role === "assistant") {
                    const failed=toolResultFailed(data.result);
                    const toolResult = failed ? toolResultErrorMessage(data.result) : typeof data.result === 'string'
                        ? data.result
                        : JSON.stringify(data.result);

                    const updated = { ...last };
                    const calls = [...(updated.toolCalls || [])];
                    // A successful generation retry resolves earlier failures of
                    // that tool in this message/workspace, retaining their detail.
                    if (!failed && ["generate_device_program", "generate_simulation"].includes(data.name)) {
                        for (let i = calls.length - 1; i >= 0; i--) {
                            const call = calls[i];
                            if (call.name === "create_project_workspace" || (call.name === data.name && !call.failed)) break;
                            if (call.name === data.name && call.failed) calls[i] = { ...call, retryResolved: true };
                        }
                    }
                    updated.toolCalls = [
                        ...calls,
                        { name: data.name, result: toolResult.substring(0, 500), failed },
                    ];
                    return [...prev.slice(0, -1), updated];
                }
                return prev;
            });
        });

        const unlistenCheck = listen("ai-generation-check", event => {
            const data=JSON.parse(event.payload as string);
            const names:Record<string,string>={matrix:"LED Matrix",temperature:"อุณหภูมิ",light:"แสง",s1:"SW1",s2:"SW2",input1:"IN1",input2:"IN2",input3:"IN3",input4:"IN4",analog1:"Analog IN1",analog2:"Analog IN2",analog3:"Analog IN3",analog4:"Analog IN4",out1:"OUT1",out2:"OUT2",usb:"USB",buzzer:"Buzzer",volume:"ระดับเสียง",matrix_idle:"สถานะจอ"};
            const features=(data.features || []).map((feature:string)=>names[feature] || feature).join(", ");
            const missingNames:Record<string,string>={servo:"เซอร์โว",pwm:"PWM",wifi:"Wi-Fi",bluetooth:"Bluetooth",rtc:"RTC",accelerometer:"ความเร่ง",analog_input:"อินพุตแอนะล็อก",parallel_tasks:"งานหลาย task",network:"เครือข่าย"};
            const missing=(data.capabilities || []).map((capability:string)=>missingNames[capability] || capability).join(", ");
            setMessages(prev=>prev.map(message=>message.id===data.messageId ? {...message,generationCheck:data.validation === "scaffold_only" ? "สร้างเฉพาะโครงโปรเจกต์แล้ว · ยังไม่มีโปรแกรมหรือไฟล์ซิมพร้อมใช้งาน รอข้อมูลหรือขั้นตอนสร้างโค้ดต่อ" : data.validation === "unsupported" ? `มีไฟล์เฟิร์มแวร์ให้ตรวจแล้ว · ซิมยังไม่รองรับ: ${missing} · ยังรันซิมงานนี้ไม่ได้ และยังไม่ได้ทดสอบ Build/บอร์ดจริง` : data.validation === "shared_behavior" ? `สร้าง C/JS จากพฤติกรรมเดียวกัน: ${features} · ยังไม่ได้ทดสอบ Build/บอร์ดจริง` : data.validation === "revision_only" ? "จับคู่เวอร์ชัน firmware/ซิมแล้ว · ยังไม่ได้ยืนยันพฤติกรรมหรือ Build" : `ตรวจช่องพัดลม ${String(data.fan).toUpperCase()} ตรงกันแล้ว · ยังไม่ได้ทดสอบ Build/บอร์ดจริง`} : message));
        });
        const unlistenDone = listen("ai-chat-done", (event) => {
            const data = (() => { try { return JSON.parse(event.payload as string); } catch { return {}; } })();
            // Capture the full API-level history (including tool_calls sequences) returned
            // by the backend so follow-up messages keep the complete context.
            if (data.history && Array.isArray(data.history)) {
                setConversationHistory(data.history);
            }
            const completedText = streamingTextRef.current || (typeof data.text === "string" ? data.text : "");
            streamingTextRef.current = "";
            setStreamingText("");
            setMessages((msgs) => {
                const last = msgs[msgs.length - 1];
                if (last && last.role === "assistant") {
                    return [...msgs.slice(0, -1), { ...last, content: completedText }];
                }
                return [...msgs, { id: crypto.randomUUID(), role: "assistant", content: completedText }];
            });
            setIsLoading(false);
            setActiveTools([]);
        });

        const unlistenError = listen("ai-chat-error", (event) => {
            const explanation = streamingTextRef.current;
            setIsLoading(false);
            streamingTextRef.current = "";
            setStreamingText("");
            setActiveTools([]);
            setMessages((prev) => {
                const last = prev[prev.length - 1];
                const explained = explanation && last?.role === "assistant"
                    ? [...prev.slice(0, -1), { ...last, content: explanation }]
                    : explanation ? [...prev, { id: crypto.randomUUID(), role: "assistant" as const, content: explanation }] : prev;
                return [...explained, { id: crypto.randomUUID(), role: "assistant", content: `❌ Error: ${event.payload as string}` }];
            });
        });

        return () => {
            unlistenActiveModel.then((f) => f());
            unlistenDelta.then((f) => f());
            unlistenToolStart.then((f) => f());
            unlistenToolResult.then((f) => f());
            unlistenDone.then((f) => f());
            unlistenCheck.then((f) => f());
            unlistenError.then((f) => f());
        };
    }, []);

    useEffect(() => {
        invoke("get_knowledge_base_files", { projectDir }).then((files) => {
            setKnowledgeFiles(files as string[]);
        });
    }, [projectDir, showSettings, isIndexing]);

    useEffect(() => {
        if (scrollRef.current) {
            scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
        }
    }, [messages, streamingText, activeTools]);

    useEffect(() => {
        if (messages.length === 0 && !currentSessionId) return;

        let sid = currentSessionId;
        if (!sid) {
            sid = crypto.randomUUID();
            setCurrentSessionId(sid);
        }

        setSessions(prev => {
            const existing = prev.find(s => s.id === sid);
            const title = existing?.title || (messages.length > 0 ? messages[0].content.substring(0, 30) + "..." : "New Chat");

            const updated = prev.filter(s => s.id !== sid);
            if (messages.length === 0 && !existing) return prev; // don't save empty without user action

            const newSession = {
                id: sid,
                title,
                messages,
                updatedAt: Date.now()
            };

            const newSessions = [newSession, ...updated];
            localStorage.setItem("vibe_chat_sessions", JSON.stringify(newSessions));
            return newSessions;
        });
    }, [messages, currentSessionId]);

    const createNewChat = () => {
        setCurrentSessionId(crypto.randomUUID());
        setMessages([]);
        setConversationHistory([]);
        setShowHistory(false);
    };

    const loadSession = (id: string) => {
        const session = sessions.find(s => s.id === id);
        if (session) {
            setCurrentSessionId(id);
            setMessages(session.messages);
            // Tool call history is not persisted — reset so the next message
            // starts a fresh API context (the UI messages still show prior content).
            setConversationHistory([]);
            setShowHistory(false);
        }
    };

    const clearChat = () => {
        if (currentSessionId) {
            setSessions(prev => {
                const updated = prev.filter(s => s.id !== currentSessionId);
                localStorage.setItem("vibe_chat_sessions", JSON.stringify(updated));
                return updated;
            });
        }
        setCurrentSessionId(crypto.randomUUID());
        setMessages([]);
        setConversationHistory([]);
    };

    const stopGeneration = () => {
        invoke("stop_ai_generation").catch(e => console.error(e));
    };

    const undoChanges = async (userMsgIndex: number) => {
        // Find the assistant message that follows this user message
        const assistantMsg = messages[userMsgIndex + 1];
        const messageId = assistantMsg?.id;
        try {
            if (messageId) {
                await invoke("undo_ai_changes", { messageId });
            }
        } catch (e) {
            // Graceful fallback: if no file backups exist, just log it.
            // We still revert the chat history below.
            console.warn("Undo file revert skipped (no backups):", e);
        }
        // Always truncate messages: remove this user message and everything after it
        setMessages(prev => prev.slice(0, userMsgIndex));
    };

    // Check if the AI response following a user message performed any write_file operations
    const assistantDidWriteFile = (userMsgIndex: number): boolean => {
        const assistantMsg = messages[userMsgIndex + 1];
        if (!assistantMsg || assistantMsg.role !== "assistant") return false;
        return assistantMsg.toolCalls?.some(tc => tc.name === "write_file") ?? false;
    };

    const reusePrompt = (content: string) => {
        setInput(content);
        // Focus the input field so the user can edit immediately
        setTimeout(() => {
            inputRef.current?.focus();
        }, 50);
    };

    const sendMessage = async (overrideInput?: string) => {
        const textToSend = overrideInput || input.trim();
        if (!textToSend || isLoading) return;

        // Guard: show settings if the active provider has no key configured
        const missingKey =
            provider === "openrouter"
                ? !openrouterApiKey
                : provider === "google"
                    ? !googleApiKey
                    : !api_key &&
                    !baseUrl.includes("localhost") &&
                    !baseUrl.includes("127.0.0.1") &&
                    !baseUrl.match(/\d+\.\d+\.\d+\.\d+/) &&
                    !baseUrl.includes("192.168.") &&
                    !baseUrl.includes("10.");

        if (missingKey) {
            setShowSettings(true);
            return;
        }

        const messageId = crypto.randomUUID();
        const userMessage: Message = { id: crypto.randomUUID(), role: "user", content: textToSend };
        const newMessages = [...messages, userMessage];
        setMessages(newMessages);
        setInput("");
        setIsLoading(true);
        streamingTextRef.current = "";
        setStreamingText("");

        // Add empty assistant message placeholder
        setMessages((prev) => [...prev, { id: messageId, role: "assistant", content: "" }]);

        // Build API message list:
        // Use conversationHistory (which retains tool_call sequences from previous turns)
        // and append only the new user message on top. This ensures follow-up requests
        // carry the full tool context that the backend needs to continue correctly.
        let userContent = textToSend;
        if (projectDir === ".") {
            userContent = `[CRITICAL SYSTEM ENFORCEMENT: NO WORKSPACE IS CURRENTLY OPEN! If the user asks to create a project from scratch and there is no active workspace, you MUST call 'create_project_workspace' FIRST. You are FORBIDDEN from using 'run_command' (e.g., mkdir) or 'write_file' to create initial folders. Wait for the tool to return the selected path before writing files.]\n\n${userContent}`;
        } else {
            let systemContext = `[CURRENT PROJECT STATE: You are working in '${projectDir}'. `;
            systemContext += `Always rely on explicitly declared variables. DO NOT invent macros. PROJECT RULE: A workspace is ALREADY OPEN. Edit files in this current project directly (read_file -> write_file on main/main.c etc.). Do NOT call 'create_project_workspace' and do NOT create a new project UNLESS the user explicitly asks to create/start a new project. If the user explicitly asks for a new project, call 'create_project_workspace' FIRST, then write the code.]\n\n`;
            userContent = `${systemContext}${userContent}\n\n[CRITICAL REMINDER: Complete the requested code with tools. For a fresh supported project, automatically create the companion with generate_device_program after create_project_workspace. For custom firmware, use read_file/write_file and generate_simulation while preserving unrelated behavior. Do not only describe code or leave Hello firmware.]`;
        }
        const newUserApiMsg = { role: "user", content: userContent };
        const apiMessages = [...conversationHistory, newUserApiMsg];

        try {
            await invoke("send_ai_message", {
                messages: apiMessages,
                projectDir,
                messageId,
                simulationEnabled: true,
                userRequest: textToSend,
                hardwareTarget: null,
                selectedBoard
            });
        } catch (err) {
            setIsLoading(false);
            setMessages((prev) => [
                ...prev.slice(0, -1), // Remove placeholder
                {
                    id: crypto.randomUUID(),
                    role: "assistant" as const,
                    content: `❌ Error: ${err}`,
                },
            ]);
        }
    };

    // Expose sendMessage to the parent (e.g. "Ask Vibe Coder to Fix" build errors)
    useEffect(() => {
        if (!sendApiRef) return;
        sendApiRef.current = (text: string) => { sendMessage(text); };
        return () => { sendApiRef.current = null; };
    });

    const saveSettings = async () => {
        try {
            await invoke("set_api_key", { key: apiKeyInput });
            await invoke("set_model", { model: modelInput });
            await invoke("set_base_url", { url: baseUrlInput });
            await invoke("set_provider", { provider: providerInput });
            await invoke("set_openrouter_api_key", { key: openrouterApiKeyInput });
            await invoke("set_openrouter_model", { model: openrouterModelInput });
            await invoke("set_google_api_key", { key: googleApiKeyInput });
            await invoke("set_google_model", { model: googleModelInput });

            setApiKey(apiKeyInput);
            setBaseUrl(baseUrlInput);
            setProvider(providerInput);
            setOpenrouterApiKey(openrouterApiKeyInput);
            setOpenrouterModel(openrouterModelInput);
            setGoogleApiKey(googleApiKeyInput);
            setGoogleModel(googleModelInput);

            setShowSettings(false);
        } catch (err) {
            console.error("Failed to save AI settings:", err);
            toast(`Failed to save AI settings: ${err}`, "error");
        }
    };

    const handleProviderChange = (newProvider: "openai" | "local" | "openrouter" | "google") => {
        setProviderInput(newProvider);
        if (newProvider === "openai") {
            setBaseUrlInput("https://api.openai.com/v1");
            setModelInput("gpt-4.1");
        } else if (newProvider === "local") {
            setBaseUrlInput("http://localhost:1234/v1");
            setModelInput("qwen2.5-coder-7b-instruct");
        } else if (newProvider === "openrouter") {
            setBaseUrlInput("https://openrouter.ai/api/v1");
        }
        // google — URL is fixed server-side
    };

    const handleKeyDown = (e: React.KeyboardEvent) => {
        if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            sendMessage();
        }
    };

    const renderMarkdown = (text: string) => {
        // Simple markdown rendering
        const lines = text.split("\n");
        const elements: React.ReactNode[] = [];
        let inCodeBlock = false;
        let codeLanguage = "";
        let codeContent: string[] = [];
        let key = 0;
        let prevLine = ""; // track the line just before the ``` fence

        for (const line of lines) {
            if (line.startsWith("```")) {
                if (inCodeBlock) {
                    let targetFile: string | null = null;
                    const langMatch = codeLanguage.replace(/\[FILE:\s*.+?\]/i, '').trim();

                    // 1. Check language part e.g. ```c [FILE: main/main.c]
                    const fileMatchLang = codeLanguage.match(/\[FILE:\s*(.+?)\]/i);
                    // 2. Check the line BEFORE the fence, e.g. [FILE: main/main.c]
                    const fileMatchPrev = prevLine.match(/\[FILE:\s*(.+?)\]/i);
                    // 3. Check first line of code content e.g. // [FILE: main/main.c]
                    const fileMatchContent = codeContent.length > 0
                        ? codeContent[0].match(/\[FILE:\s*(.+?)\]/i)
                        : null;

                    if (fileMatchLang?.[1]) {
                        targetFile = fileMatchLang[1].trim();
                    } else if (fileMatchPrev?.[1]) {
                        targetFile = fileMatchPrev[1].trim();
                    } else if (fileMatchContent?.[1]) {
                        targetFile = fileMatchContent[1].trim();
                        // Remove the [FILE:...] line from actual code content
                        codeContent = codeContent.slice(1);
                    }

                    const currentTargetFile = targetFile;
                    const currentCodeContent = [...codeContent];

                    elements.push(
                        <div key={key++} className="my-2 rounded-lg overflow-hidden relative group/code" style={{ border: '1px solid var(--border-color)' }}>
                            <div className="px-3 py-1.5 text-[10px] font-mono flex justify-between items-center" style={{ backgroundColor: 'var(--bg-hover)', color: 'var(--text-muted)', borderBottom: '1px solid var(--border-color)' }}>
                                <span>{currentTargetFile ? <><span className="font-bold" style={{ color: 'var(--accent)' }}>{currentTargetFile}</span> <span className="uppercase opacity-50 ml-2">{langMatch}</span></> : <span className="uppercase">{langMatch || 'code'}</span>}</span>
                                <ApplyButton
                                    targetFile={currentTargetFile ? currentTargetFile.split('/').pop() : null}
                                    onApply={() => {
                                        if (currentTargetFile && onApplyToFile) {
                                            onApplyToFile(currentTargetFile, currentCodeContent.join("\n"));
                                        } else {
                                            onInjectCode(currentCodeContent.join("\n"));
                                        }
                                    }}
                                />
                            </div>
                            <pre className="p-3 overflow-x-auto text-xs" style={{ backgroundColor: 'var(--bg-terminal)' }}>
                                <code>{currentCodeContent.join("\n")}</code>
                            </pre>
                        </div>
                    );

                    inCodeBlock = false;
                    codeContent = [];
                    codeLanguage = "";
                } else {
                    inCodeBlock = true;
                    codeLanguage = line.slice(3).trim();
                }
                prevLine = line;
            } else if (inCodeBlock) {
                codeContent.push(line);
            } else if (line.startsWith("### ")) {
                prevLine = line;
                elements.push(
                    <h4 key={key++} className="font-bold text-sm mt-3 mb-1" style={{ color: 'var(--accent)' }}>
                        {line.slice(4)}
                    </h4>
                );
            } else if (line.startsWith("## ")) {
                prevLine = line;
                elements.push(
                    <h3 key={key++} className="font-bold text-base mt-3 mb-1" style={{ color: 'var(--accent)' }}>
                        {line.slice(3)}
                    </h3>
                );
            } else if (line.startsWith("# ")) {
                prevLine = line;
                elements.push(
                    <h2 key={key++} className="font-bold text-lg mt-3 mb-1" style={{ color: 'var(--accent)' }}>
                        {line.slice(2)}
                    </h2>
                );
            } else if (line.startsWith("- ") || line.startsWith("* ")) {
                prevLine = line;
                elements.push(
                    <div key={key++} className="flex gap-2 ml-2">
                        <span style={{ color: 'var(--accent)' }}>•</span>
                        <span>{renderInlineCode(line.slice(2))}</span>
                    </div>
                );
            } else if (line.match(/^\d+\. /)) {
                prevLine = line;
                const num = line.match(/^(\d+)\. /)?.[1];
                elements.push(
                    <div key={key++} className="flex gap-2 ml-2">
                        <span className="text-red-500 font-mono text-xs min-w-[1.2em]">{num}.</span>
                        <span>{renderInlineCode(line.replace(/^\d+\. /, ""))}</span>
                    </div>
                );
            } else if (line.trim() === "") {
                prevLine = "";
                elements.push(<div key={key++} className="h-2" />);
            } else if (line.match(/^\[FILE:\s*.+?\]/i)) {
                // [FILE:] tag on its own line — render as a subtle label and track as prevLine
                prevLine = line;
                elements.push(
                    <div key={key++} className="text-[10px] text-red-500/70 font-mono mt-2 flex items-center gap-1">
                        <span>📄</span>{line}
                    </div>
                );
            } else {
                prevLine = line;
                elements.push(
                    <p key={key++}>{renderInlineCode(line)}</p>
                );
            }
        }

        // Handle unclosed code block
        if (inCodeBlock) {
            elements.push(
                <div key={key++} className="my-2 rounded-lg overflow-hidden">
                    {codeLanguage && (
                        <div className="bg-neutral-700 px-3 py-1 text-[10px] text-neutral-400 font-mono uppercase">
                            {codeLanguage}
                        </div>
                    )}
                    <pre className="bg-neutral-800 p-3 overflow-x-auto text-xs">
                        <code>{codeContent.join("\n")}</code>
                    </pre>
                </div>
            );
        }

        return elements;
    };

    const renderInlineCode = (text: string) => {
        const parts = text.split(/(`[^`]+`)/g);
        return parts.map((part, i) => {
            if (part.startsWith("`") && part.endsWith("`")) {
                return (
                    <code key={i} className="px-1.5 py-0.5 rounded text-xs font-mono" style={{ backgroundColor: 'var(--bg-hover)', color: 'var(--accent)' }}>
                        {part.slice(1, -1)}
                    </code>
                );
            }
            // Bold
            const boldParts = part.split(/(\*\*[^*]+\*\*)/g);
            return boldParts.map((bp, j) => {
                if (bp.startsWith("**") && bp.endsWith("**")) {
                    return <strong key={`${i}-${j}`}>{bp.slice(2, -2)}</strong>;
                }
                return <span key={`${i}-${j}`}>{bp}</span>;
            });
        });
    };

    return (
        <div className="flex flex-col h-full" style={{ backgroundColor: 'var(--bg-panel)', color: 'var(--text-primary)' }}>
            {/* Header */}
            <div className="h-10 flex items-center justify-between px-4 backdrop-blur-sm shrink-0" style={{ borderBottom: '1px solid var(--border-color)', backgroundColor: 'var(--bg-sidebar)' }}>
                <div className="flex items-center gap-2">
                    <img src="/app-icon.png" alt="icon" className="w-5 h-5" />
                    <span className="text-xs font-bold tracking-wide" style={{ color: 'var(--text-primary)' }}>
                        Vibe Coder
                    </span>
                    {activeModelBadge ? (
                        <span className="text-[9px] px-1.5 py-0.5 rounded font-bold uppercase" style={{ background: 'var(--pms-293-pale)', color: 'var(--accent)', border: '1px solid var(--accent)' }}>
                            {activeModelBadge}
                        </span>
                    ) : (
                        <span className={`text-[8px] px-1.5 py-0.5 rounded font-bold uppercase ${provider === "openai" ? "bg-violet-500/10 text-violet-400" :
                            provider === "openrouter" ? "bg-orange-500/10 text-orange-400" :
                                provider === "google" ? "bg-red-500/10 text-red-400" :
                                    "bg-emerald-500/10 text-emerald-400"
                            }`}>
                            {provider === "openai" ? "Cloud" : provider === "openrouter" ? "OpenRouter" : provider === "google" ? "Google AI" : "Local"}
                        </span>
                    )}
                </div>
                <div className="flex items-center gap-2">
                    <button
                        onClick={createNewChat}
                        className="text-neutral-500 hover:text-emerald-400 transition-colors"
                        title="➕ แชทใหม่"
                    >
                        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4v16m8-8H4" />
                        </svg>
                    </button>
                    <button
                        onClick={() => setShowHistory(true)}
                        className="text-neutral-500 hover:text-red-400 transition-colors"
                        title="🕒 ประวัติแชท"
                    >
                        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z" />
                        </svg>
                    </button>
                    <button
                        onClick={clearChat}
                        className="text-neutral-500 hover:text-rose-400 transition-colors"
                        title="🗑️ ล้างข้อความ"
                    >
                        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M19 7l-.867 12.142A2 2 0 0116.138 21H7.862a2 2 0 01-1.995-1.858L5 7m5 4v6m4-6v6m1-10V4a1 1 0 00-1-1h-4a1 1 0 00-1 1v3M4 7h16" />
                        </svg>
                    </button>
                    <div className="w-px h-4 bg-neutral-700 mx-1"></div>
                    <button
                        onClick={() => setShowSettings(true)}
                        className="text-neutral-500 hover:text-violet-400 transition-colors"
                        title="Settings"
                    >
                        <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.066 2.573c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.573 1.066c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.066-2.573c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z" />
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" />
                        </svg>
                    </button>
                </div>
            </div>

            <div className="px-3 py-2 flex items-center gap-2 text-xs" style={{ borderBottom: '1px solid var(--border-color)' }}>
                <span className="flex-1">สร้างไฟล์ Simulator คู่กับเฟิร์มแวร์อัตโนมัติ</span>
                <button onClick={onOpenSimulator} aria-label="Run Sim จาก Vibe Coder" title="เปิด Unity เพื่อต่ออุปกรณ์ แล้วกด ▶ ที่มุมขวาล่าง" className="shrink-0 rounded bg-teal-700 hover:bg-teal-800 px-2 py-1 font-semibold text-white">Run Sim</button>
            </div>

            {/* History Modal */}
            {showHistory && (
                <div className="absolute inset-0 backdrop-blur-sm flex items-center justify-center z-50" style={{ backgroundColor: 'rgba(0,0,0,0.5)' }} onClick={(e) => { if (e.target === e.currentTarget) setShowHistory(false) }}>
                    <div className="rounded-xl p-6 w-96 overflow-y-auto max-h-[90vh] animate-fadein" style={{ backgroundColor: 'var(--bg-modal)', border: '1px solid var(--border-color)', boxShadow: 'var(--shadow-lg)' }}>
                        <div className="flex items-center justify-between mb-4">
                            <h3 className="text-sm font-bold" style={{ color: 'var(--text-primary)' }}>ประวัติแชท (Chat History)</h3>
                            <button onClick={() => setShowHistory(false)} className="text-neutral-500 hover:text-neutral-300">
                                <svg className="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" /></svg>
                            </button>
                        </div>
                        <div className="space-y-2">
                            {sessions.length === 0 ? (
                                <p className="text-xs text-neutral-500 text-center py-4">ไม่มีประวัติการแชท</p>
                            ) : (
                                sessions.sort((a, b) => b.updatedAt - a.updatedAt).map(session => (
                                    <button
                                        key={session.id}
                                        onClick={() => loadSession(session.id)}
                                        className="w-full text-left p-3 rounded-lg border transition-colors"
                                        style={currentSessionId === session.id
                                            ? { backgroundColor: 'var(--bg-active)', borderColor: 'var(--accent)', color: 'var(--accent)' }
                                            : { backgroundColor: 'var(--bg-hover)', borderColor: 'var(--border-color)', color: 'var(--text-secondary)' }
                                        }
                                    >
                                        <div className="font-medium text-sm truncate">{session.title}</div>
                                        <div className="text-[10px] opacity-60 mt-1">
                                            {new Date(session.updatedAt).toLocaleString("th-TH")} • {session.messages.length} messages
                                        </div>
                                    </button>
                                ))
                            )}
                        </div>
                    </div>
                </div>
            )}

            {/* Settings Modal */}
            {showSettings && (
                <div className="absolute inset-0 backdrop-blur-sm flex items-center justify-center z-50" style={{ backgroundColor: 'rgba(0,0,0,0.5)' }}>
                    <div className="rounded-xl p-6 w-96 overflow-y-auto max-h-[90vh] animate-fadein" style={{ backgroundColor: 'var(--bg-modal)', border: '1px solid var(--border-color)', boxShadow: 'var(--shadow-lg)' }}>
                        <h3 className="text-sm font-bold mb-4" style={{ color: 'var(--text-primary)' }}>
                            AI Provider Settings
                        </h3>

                        {/* Provider Switcher Tabs — single-select: only one tab can be active */}
                        <div className="flex p-1 rounded-lg mb-6 gap-1" style={{ backgroundColor: 'var(--bg-terminal)', border: '1px solid var(--border-color)' }}>
                            <button
                                onClick={() => handleProviderChange("openai")}
                                className="flex-1 py-1.5 text-[10px] font-bold uppercase tracking-wider rounded transition-all"
                                style={providerInput === 'openai' ? { backgroundColor: 'var(--accent)', color: '#fff', boxShadow: 'var(--shadow-sm)' } : { color: 'var(--text-muted)' }}
                            >
                                Cloud (OpenAI)
                            </button>
                            <button
                                onClick={() => handleProviderChange("openrouter")}
                                className={`flex-1 py-1.5 text-[10px] font-bold uppercase tracking-wider rounded transition-all ${providerInput === "openrouter" ? "bg-orange-500 text-white shadow-lg shadow-orange-500/20" : "text-neutral-500 hover:text-neutral-300"}`}
                            >
                                OpenRouter
                            </button>
                            <button
                                onClick={() => handleProviderChange("local")}
                                className="flex-1 py-1.5 text-[10px] font-bold uppercase tracking-wider rounded transition-all"
                                style={providerInput === 'local' ? { backgroundColor: 'var(--success)', color: '#fff' } : { color: 'var(--text-muted)' }}
                            >
                                Local
                            </button>
                            <button
                                onClick={() => handleProviderChange("google")}
                                className={`flex-1 py-1.5 text-[10px] font-bold uppercase tracking-wider rounded transition-all ${providerInput === "google" ? "bg-red-600 text-white shadow-lg shadow-red-500/20" : "text-neutral-500 hover:text-neutral-300"}`}
                            >
                                Google
                            </button>
                        </div>

                        <div className="space-y-4 mb-6">
                            {providerInput === "openai" && (
                                <div className="space-y-4 animate-in fade-in slide-in-from-top-1 duration-200">
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-1 flex justify-between items-center">
                                            <span>OpenAI API Key</span>
                                            <a href="https://platform.openai.com/api-keys" target="_blank" rel="noreferrer" className="text-[10px] text-violet-400 hover:underline">Get Key ↗</a>
                                        </label>
                                        <input
                                            type="password"
                                            value={apiKeyInput}
                                            onChange={(e) => setApiKeyInput(e.target.value)}
                                            placeholder="sk-..."
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-violet-500 transition-colors"
                                        />
                                    </div>
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-1 flex justify-between items-center">
                                            <span>Cloud Base URL</span>
                                            <span className="text-[10px] text-neutral-500 normal-case tracking-normal font-normal">ขั้นสูง — ค่า default ใช้ OpenAI ได้เลย</span>
                                        </label>
                                        <input
                                            type="text"
                                            value={baseUrlInput}
                                            onChange={(e) => setBaseUrlInput(e.target.value)}
                                            placeholder="https://api.openai.com/v1"
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-xs text-neutral-200 focus:outline-none focus:border-violet-500 transition-colors font-mono"
                                        />
                                    </div>
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-2 flex justify-between items-center font-bold uppercase tracking-wider">
                                            <span>Cloud Model</span>
                                            <a href="https://platform.openai.com/docs/models" target="_blank" rel="noreferrer" className="text-[10px] text-violet-400 hover:underline normal-case tracking-normal font-normal">Browse all models ↗</a>
                                        </label>
                                        <select
                                            value={modelInput}
                                            onChange={(e) => setModelInput(e.target.value)}
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-violet-500 transition-colors appearance-none cursor-pointer"
                                            style={{ backgroundImage: `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%2394a3b8' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M6 9l6 6 6-6'/%3E%3C/svg%3E")`, backgroundRepeat: "no-repeat", backgroundPosition: "right 12px center" }}
                                        >
                                            <optgroup label="🌟 GPT-5.6 Series (Newest)">
                                                <option value="gpt-5.6-astra">🌟 GPT-5.6 Astra (Most Powerful)</option>
                                                <option value="gpt-5.6-terra">GPT-5.6 Terra (Balanced)</option>
                                                <option value="gpt-5.6-luna">GPT-5.6 Luna (Fast &amp; Efficient)</option>
                                            </optgroup>
                                            <optgroup label="⭐ GPT-4.1 Series">
                                                <option value="gpt-4.1">⭐ GPT-4.1 (Best Coding + Vision)</option>
                                                <option value="gpt-4.1-mini">GPT-4.1 Mini (Fast &amp; Cheap)</option>
                                                <option value="gpt-4.1-nano">GPT-4.1 Nano (Lightest)</option>
                                            </optgroup>
                                            <optgroup label="🚀 GPT-4o Series">
                                                <option value="gpt-4o">GPT-4o (Vision + Tools)</option>
                                                <option value="gpt-4o-mini">GPT-4o Mini</option>
                                            </optgroup>
                                            <optgroup label="🧠 Reasoning Series">
                                                <option value="o3">o3 (Best Reasoning)</option>
                                                <option value="o4-mini">o4-mini (Reasoning — Fast)</option>
                                                <option value="o3-mini">o3-mini (Reasoning — Economy)</option>
                                            </optgroup>
                                        </select>
                                        <input
                                            type="text"
                                            value={modelInput}
                                            onChange={(e) => setModelInput(e.target.value)}
                                            placeholder="หรือพิมพ์ Model ID เอง เช่น gpt-4.1"
                                            className="w-full mt-1.5 bg-neutral-900 border border-neutral-700 rounded-lg px-3 py-1.5 text-xs text-neutral-300 focus:outline-none focus:border-violet-500 transition-colors font-mono"
                                        />
                                    </div>
                                </div>
                            )}



                            {providerInput === "local" && (
                                <div className="space-y-4 animate-in fade-in slide-in-from-top-1 duration-200">
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-1 block">
                                            Local / LAN Server URL
                                        </label>
                                        <input
                                            type="text"
                                            value={baseUrlInput}
                                            onChange={(e) => setBaseUrlInput(e.target.value)}
                                            placeholder="http://localhost:1234  หรือ  http://192.168.x.x:1234"
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-emerald-500 transition-colors"
                                        />
                                        <div className="mt-1.5 space-y-0.5">
                                            <p className="text-[10px] text-neutral-500">✅ /v1 จะถูกเติมให้อัตโนมัติถ้ายังไม่มี</p>
                                            <p className="text-[10px] text-neutral-600">เช่น: localhost:1234 · 192.168.1.x:1234 · 10.x.x.x:1234 · Ollama: :11434</p>
                                        </div>
                                    </div>
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-1 block">
                                            Local Model ID
                                        </label>
                                        <input
                                            type="text"
                                            value={modelInput}
                                            onChange={(e) => setModelInput(e.target.value)}
                                            placeholder="qwen2.5-coder-7b-instruct"
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-emerald-500 transition-colors"
                                        />
                                        <p className="text-[10px] text-amber-500 mt-1 font-bold">⚠️ Must match the "Model ID" in LM Studio</p>
                                    </div>
                                    <div>
                                        <label className="text-xs text-neutral-400 mb-1 block">
                                            Local API Key (Keep empty if not needed)
                                        </label>
                                        <input
                                            type="password"
                                            value={apiKeyInput}
                                            onChange={(e) => setApiKeyInput(e.target.value)}
                                            placeholder="not required for local"
                                            className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-emerald-500 transition-colors opacity-50"
                                        />
                                    </div>
                                </div>
                            )}
                        </div>

                        {providerInput === "openrouter" && (
                            <div className="space-y-4 animate-in fade-in slide-in-from-top-1 duration-200">
                                <div className="flex items-center gap-2 p-2 bg-orange-500/5 border border-orange-500/20 rounded-lg">
                                    <span className="text-orange-400 text-[10px]">🔀</span>
                                    <p className="text-[10px] text-orange-300/80">
                                        OpenRouter lets you access hundreds of AI models via a single API.
                                    </p>
                                </div>
                                <div>
                                    <label className="text-xs text-neutral-400 mb-1 flex justify-between items-center">
                                        <span>OpenRouter API Key</span>
                                        <a href="https://openrouter.ai/keys" target="_blank" rel="noreferrer" className="text-[10px] text-orange-400 hover:underline">Get Free Key ↗</a>
                                    </label>
                                    <input
                                        type="password"
                                        value={openrouterApiKeyInput}
                                        onChange={(e) => setOpenrouterApiKeyInput(e.target.value)}
                                        placeholder="sk-or-..."
                                        className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-orange-500 transition-colors"
                                    />
                                </div>
                                <div>
                                    <label className="text-xs text-neutral-400 mb-1.5 flex justify-between items-center font-bold uppercase tracking-wider">
                                        <span>OpenRouter Model</span>
                                        <a href="https://openrouter.ai/models" target="_blank" rel="noreferrer" className="text-[10px] text-orange-400 hover:underline normal-case tracking-normal font-normal">Browse all models ↗</a>
                                    </label>
                                    <select
                                        value={openrouterModelInput}
                                        onChange={(e) => setOpenrouterModelInput(e.target.value)}
                                        className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-orange-500 transition-colors appearance-none cursor-pointer"
                                        style={{ backgroundImage: `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%2394a3b8' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M6 9l6 6 6-6'/%3E%3C/svg%3E")`, backgroundRepeat: "no-repeat", backgroundPosition: "right 12px center" }}
                                    >
                                        <optgroup label="🆓 Free — Best for Coding">
                                            <option value="google/gemini-2.5-flash:free">⭐ Gemini 2.5 Flash (Fast &amp; Free)</option>
                                            <option value="google/gemini-2.5-flash-lite:free">Gemini 2.5 Flash Lite (Lightest — Free)</option>
                                            <option value="meta-llama/llama-3.3-70b-instruct:free">Llama 3.3 70B Instruct (Free)</option>
                                            <option value="deepseek/deepseek-chat-v3-0324:free">DeepSeek V3 0324 (Free)</option>
                                            <option value="deepseek/deepseek-r1:free">DeepSeek R1 (Reasoning — Free)</option>
                                            <option value="qwen/qwen3-235b-a22b:free">Qwen3 235B A22B (Free)</option>
                                            <option value="qwen/qwen-2.5-coder-32b-instruct:free">Qwen 2.5 Coder 32B (Free)</option>
                                            <option value="mistralai/mistral-small-3.2:free">Mistral Small 3.2 (Free)</option>
                                        </optgroup>
                                        <optgroup label="🆓 Free — Auto Fallback">
                                            <option value="openrouter/free">🔄 Auto Free (Smart Multi-Model Fallback)</option>
                                        </optgroup>
                                        <optgroup label="🏆 Premium — Claude (Anthropic)">
                                            <option value="anthropic/claude-opus-4-5">⭐ Claude Opus 4.5 (Best Reasoning)</option>
                                            <option value="anthropic/claude-sonnet-4-5">Claude Sonnet 4.5 (Best Coder)</option>
                                            <option value="anthropic/claude-haiku-3-5">Claude Haiku 3.5 (Fast)</option>
                                        </optgroup>
                                        <optgroup label="✨ Premium — Google Gemini">
                                            <option value="google/gemini-2.5-pro">⭐ Gemini 2.5 Pro (Best Reasoning)</option>
                                            <option value="google/gemini-2.5-flash">Gemini 2.5 Flash (Fast &amp; Smart)</option>
                                            <option value="google/gemini-2.5-flash-lite">Gemini 2.5 Flash Lite (Lightest)</option>
                                        </optgroup>
                                        <optgroup label="🚀 Premium — OpenAI">
                                            <option value="openai/gpt-4.1">GPT-4.1 (Best Coding)</option>
                                            <option value="openai/gpt-4.1-mini">GPT-4.1 Mini (Fast &amp; Cheap)</option>
                                            <option value="openai/o3">o3 (Best Reasoning)</option>
                                            <option value="openai/o4-mini">o4-mini (Reasoning Fast)</option>
                                        </optgroup>
                                        <optgroup label="🐉 Premium — DeepSeek">
                                            <option value="deepseek/deepseek-r1">DeepSeek R1 (Reasoning)</option>
                                            <option value="deepseek/deepseek-chat-v3-0324">DeepSeek V3 0324 (Coding)</option>
                                        </optgroup>
                                        <optgroup label="🌊 Premium — Mistral">
                                            <option value="mistralai/mistral-medium-3">Mistral Medium 3 (Balanced)</option>
                                            <option value="mistralai/devstral-small">Devstral Small (Best Coder)</option>
                                            <option value="mistralai/codestral-2501">Codestral 2501 (Best Coder)</option>
                                        </optgroup>
                                        <optgroup label="⚡ Premium — Qwen">
                                            <option value="qwen/qwen3-235b-a22b">Qwen3 235B A22B (Powerful)</option>
                                            <option value="qwen/qwen3-30b-a3b">Qwen3 30B A3B (Efficient)</option>
                                            <option value="qwen/qwen-2.5-72b-instruct">Qwen 2.5 72B (Stable)</option>
                                            <option value="qwen/qwen-2.5-coder-32b-instruct">Qwen 2.5 Coder 32B</option>
                                        </optgroup>
                                    </select>
                                    <input
                                        type="text"
                                        value={openrouterModelInput}
                                        onChange={(e) => setOpenrouterModelInput(e.target.value)}
                                        placeholder="หรือพิมพ์ Model ID เอง เช่น anthropic/claude-opus-4-5"
                                        className="w-full mt-1.5 bg-neutral-900 border border-neutral-700 rounded-lg px-3 py-1.5 text-xs text-neutral-300 focus:outline-none focus:border-orange-500 transition-colors font-mono"
                                    />
                                </div>
                            </div>
                        )}

                        {providerInput === "google" && (
                            <div className="space-y-4 animate-in fade-in slide-in-from-top-1 duration-200">
                                <div className="flex items-center gap-2 p-2 bg-red-500/5 border border-red-500/20 rounded-lg">
                                    <span className="text-red-400 text-[10px]">💡</span>
                                    <p className="text-[10px] text-red-300/80">
                                        We link directly to Google AI Studio.
                                        Rate limits apply to free-tier accounts.
                                    </p>
                                </div>
                                <div>
                                    <label className="text-xs text-neutral-400 mb-1 block flex justify-between">
                                        <span>Google AI API Key</span>
                                        <a href="https://aistudio.google.com/app/apikey" target="_blank" rel="noreferrer" className="text-[10px] text-red-400 hover:underline">
                                            Get Free Key ↗
                                        </a>
                                    </label>
                                    <input
                                        type="password"
                                        value={googleApiKeyInput}
                                        onChange={(e) => setGoogleApiKeyInput(e.target.value)}
                                        placeholder="AIzaSy..."
                                        className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-red-500 transition-colors"
                                    />
                                </div>
                                <div>
                                    <label className="text-xs text-neutral-400 mb-1.5 flex justify-between items-center font-bold uppercase tracking-wider">
                                        <span>Gemini Model</span>
                                        <a href="https://ai.google.dev/gemini-api/docs/models/gemini" target="_blank" rel="noreferrer" className="text-[10px] text-red-400 hover:underline normal-case tracking-normal font-normal">Browse all models ↗</a>
                                    </label>
                                    <select
                                        value={googleModelInput}
                                        onChange={(e) => setGoogleModelInput(e.target.value)}
                                        className="w-full bg-neutral-900 border border-neutral-600 rounded-lg px-3 py-2 text-sm text-neutral-200 focus:outline-none focus:border-red-500 transition-colors appearance-none cursor-pointer"
                                        style={{ backgroundImage: `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%2394a3b8' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M6 9l6 6 6-6'/%3E%3C/svg%3E")`, backgroundRepeat: "no-repeat", backgroundPosition: "right 12px center" }}
                                    >
                                        <optgroup label="🔥 Gemini 2.5 Series (Newest)">
                                            <option value="gemini-2.5-pro">⭐ Gemini 2.5 Pro (Best Coding + Reasoning)</option>
                                            <option value="gemini-2.5-flash">Gemini 2.5 Flash (Fast — Free tier)</option>
                                            <option value="gemini-2.5-flash-lite">Gemini 2.5 Flash Lite (Lightest — Free)</option>
                                        </optgroup>
                                        <optgroup label="🚀 Gemini 2.0 Series (Stable)">
                                            <option value="gemini-2.0-flash">Gemini 2.0 Flash (Stable)</option>
                                        </optgroup>
                                        <optgroup label="📦 Gemini 1.5 Series (Legacy)">
                                            <option value="gemini-1.5-pro">Gemini 1.5 Pro (Longer Context — Paid)</option>
                                            <option value="gemini-1.5-flash">Gemini 1.5 Flash (Stable — Free)</option>
                                        </optgroup>
                                    </select>
                                    <input
                                        type="text"
                                        value={googleModelInput}
                                        onChange={(e) => setGoogleModelInput(e.target.value)}
                                        placeholder="หรือพิมพ์ Model ID เอง เช่น gemini-2.5-pro"
                                        className="w-full mt-1.5 bg-neutral-900 border border-neutral-700 rounded-lg px-3 py-1.5 text-xs text-neutral-300 focus:outline-none focus:border-red-500 transition-colors font-mono"
                                    />
                                </div>
                            </div>
                        )}

                        <div className="border-t border-neutral-700 pt-4 mb-6">
                            <label className="text-[10px] font-bold text-neutral-500 uppercase tracking-widest mb-3 block">
                                Extra Capabilities
                            </label>
                            <div className="bg-neutral-900/50 border border-neutral-700 rounded-lg p-3">
                                <div className="flex items-center gap-2 mb-1">
                                    <div className="w-1.5 h-1.5 rounded-full bg-emerald-500 animate-pulse" />
                                    <span className="text-xs font-bold text-neutral-300">Web Search Enabled</span>
                                </div>
                                <p className="text-[10px] text-neutral-500">
                                    AI will automatically search DuckDuckGo for documentation and technical info. No API key required.
                                </p>
                            </div>

                            <div className="mt-4">
                                <label className="text-[10px] font-bold text-neutral-500 uppercase tracking-widest mb-2 block flex justify-between items-center">
                                    Local Knowledge Base
                                    <div className="flex items-center gap-2">
                                        <button
                                            onClick={() => {
                                                setIsIndexing(true);
                                                invoke("refresh_knowledge_base", { projectDir })
                                                    .then(() => invoke("get_knowledge_base_files", { projectDir }))
                                                    .then(f => setKnowledgeFiles(f as string[]))
                                                    .finally(() => setIsIndexing(false));
                                            }}
                                            disabled={isIndexing}
                                            className={`text-[10px] flex items-center gap-1 ${isIndexing ? 'text-neutral-500' : 'text-emerald-400 hover:underline'}`}
                                        >
                                            <svg className={`w-2.5 h-2.5 ${isIndexing ? 'animate-spin' : ''}`} fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15" />
                                            </svg>
                                            {isIndexing ? 'Indexing...' : 'Re-index'}
                                        </button>
                                        <button
                                            onClick={() => invoke("add_knowledge_base_files", { projectDir }).then(() => invoke("get_knowledge_base_files", { projectDir }).then(f => setKnowledgeFiles(f as string[]))).catch(err => { console.error("Error adding file:", err); toast("Could not add knowledge base files.", "error"); })}
                                            className="text-[10px] text-red-400 hover:underline flex items-center gap-1"
                                        >
                                            <svg className="w-2.5 h-2.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4v16m8-8H4" />
                                            </svg>
                                            Add Files
                                        </button>
                                        <button
                                            onClick={() => invoke("open_knowledge_base_folder", { projectDir }).then(() => invoke("get_knowledge_base_files", { projectDir }).then(f => setKnowledgeFiles(f as string[])))}
                                            className="text-[10px] text-violet-400 hover:underline flex items-center gap-1"
                                        >
                                            <svg className="w-2.5 h-2.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z" />
                                            </svg>
                                            Open
                                        </button>
                                    </div>
                                </label>
                                <div className="space-y-2">
                                    <div className="flex flex-wrap gap-1.5 min-h-[40px] p-2 bg-neutral-900/50 border border-neutral-700 rounded-lg">
                                        {knowledgeFiles.length === 0 ? (
                                            <span className="text-[10px] text-neutral-600 italic">No custom docs added...</span>
                                        ) : (
                                            knowledgeFiles.map(file => {
                                                const isEnabled = !file.endsWith('.disabled');
                                                const displayFileName = file.replace('.disabled', '');
                                                return (
                                                    <div key={file} className={`flex items-center gap-1.5 px-2 py-0.5 border rounded text-[10px] transition-colors ${isEnabled ? 'bg-neutral-800 border-neutral-600 text-neutral-300' : 'bg-neutral-900 border-neutral-800 text-neutral-600'}`}>
                                                        {isEnabled ? (
                                                            <svg className="w-2.5 h-2.5 text-violet-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z" />
                                                            </svg>
                                                        ) : (
                                                            <svg className="w-2.5 h-2.5 text-neutral-600" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z" />
                                                            </svg>
                                                        )}
                                                        <span className={`truncate max-w-[150px] ${!isEnabled ? 'line-through opacity-70' : ''}`} title={file}>{displayFileName}</span>
                                                        <button
                                                            onClick={(e) => {
                                                                e.stopPropagation();
                                                                invoke("toggle_knowledge_base_file", { projectDir, fileName: file })
                                                                    .then(() => invoke("get_knowledge_base_files", { projectDir }))
                                                                    .then(f => setKnowledgeFiles(f as string[]))
                                                                    .catch(err => { console.error("Failed to toggle file:", err); toast("Could not update knowledge base file.", "error"); });
                                                            }}
                                                            className={`p-0.5 rounded transition-colors ml-1 ${isEnabled ? 'text-amber-400/50 hover:text-amber-400' : 'text-emerald-400/50 hover:text-emerald-400'}`}
                                                            title={isEnabled ? "ซ่อนไฟล์จากแชท (Disable)" : "เปิดใช้งานในแชท (Enable)"}
                                                        >
                                                            {isEnabled ? (
                                                                <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13.875 18.825A10.05 10.05 0 0112 19c-4.478 0-8.268-2.943-9.543-7a9.97 9.97 0 011.563-3.029m5.858.908a3 3 0 114.243 4.243M9.878 9.878l4.242 4.242M9.88 9.88l-3.29-3.29m7.532 7.532l3.29 3.29M3 3l3.59 3.59m0 0A9.953 9.953 0 0112 5c4.478 0 8.268 2.943 9.543 7a10.025 10.025 0 01-4.132 5.411m0 0L21 21" /></svg>
                                                            ) : (
                                                                <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" /><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z" /></svg>
                                                            )}
                                                        </button>
                                                    </div>
                                                );
                                            })
                                        )}
                                    </div>
                                    <p className="text-[10px] text-neutral-500">Add .txt or .md files to `/knowledge_base` to give the AI project-specific context.</p>
                                </div>
                            </div>
                        </div>

                        <div className="flex gap-2">
                            <button
                                onClick={() => setShowSettings(false)}
                                className="flex-1 py-2 text-sm rounded-lg transition-colors"
                                style={{ backgroundColor: 'var(--bg-hover)', color: 'var(--text-secondary)', border: '1px solid var(--border-color)' }}
                            >
                                Cancel
                            </button>
                            <button
                                onClick={saveSettings}
                                className="flex-1 py-2 text-sm text-white rounded-lg transition-colors font-medium"
                                style={{ backgroundColor: 'var(--accent)' }}
                            >
                                Save
                            </button>
                        </div>
                    </div>
                </div>
            )}

            {/* Messages */}
            <div
                ref={scrollRef}
                className="flex-1 overflow-y-auto p-4 space-y-4" style={{ backgroundColor: 'var(--bg-main)' }}
            >
                {messages.length === 0 && !isLoading && (
                    <div className="flex flex-col items-center justify-center h-full text-center opacity-50">
                        <div className="w-12 h-12 rounded-xl flex items-center justify-center mb-3" style={{ background: 'var(--pms-293-pale)', border: '1px solid var(--accent)' }}>
                            <span className="text-lg">✨</span>
                        </div>
                        <p className="text-sm text-neutral-500 font-medium">
                            Ask me anything about your ESP-IDF project
                        </p>
                        <p className="text-xs text-neutral-600 mt-1">
                            I can read, write files, and run commands
                        </p>
                    </div>
                )}

                {messages.map((msg, i) => (
                    <div
                        key={i}
                        className={`flex flex-col mb-2 group/msg ${msg.role === "user" ? "items-end" : "items-start"}`}
                    >
                        <div
                            className={`max-w-[90%] rounded-xl px-4 py-3 text-sm leading-relaxed ${msg.role === 'user' ? 'rounded-br-sm' : 'rounded-bl-sm'}`}
                            style={msg.role === 'user'
                                ? { backgroundColor: 'var(--accent)', color: '#fff' }
                                : { backgroundColor: 'var(--bg-panel)', color: 'var(--text-primary)', border: '1px solid var(--border-color)' }
                            }
                        >
                            {msg.role === "assistant" ? (
                                <>
                                    {/* Tool call indicators */}
                                    {msg.toolCalls?.map((tc, j) => (
                                        <div
                                            key={j}
                                            className="min-w-0 text-xs mb-2 rounded-lg px-2 py-1.5" style={{ backgroundColor: 'var(--bg-hover)', color: 'var(--text-muted)' }}
                                        >
                                            <div className="flex min-w-0 items-center gap-2">
                                                <span className={tc.retryResolved ? "text-amber-400" : tc.failed ? "text-red-400" : "text-emerald-400"}>⚡</span>
                                                <span className="min-w-0 flex-1 truncate font-mono" title={tc.name}>{tc.name}</span>
                                                <span className="shrink-0" aria-label={tc.retryResolved ? "Tool retry succeeded" : tc.failed ? "Tool failed" : "Tool completed"}>{tc.retryResolved ? "↻" : tc.failed ? "✗" : "✓"}</span>
                                            </div>
                                            {tc.retryResolved && <p className="mt-2 font-medium" style={{ color: 'var(--text-primary)' }}>ลองใหม่สำเร็จแล้ว · ข้อความด้านล่างคือข้อผิดพลาดครั้งก่อน</p>}
                                            {tc.failed && <p role={tc.retryResolved ? undefined : "alert"} className="mt-2 whitespace-pre-wrap break-words" style={{ color: 'var(--text-primary)' }}>{toolResultFailed(tc.result) ? toolResultErrorMessage(tc.result) : tc.result}</p>}
                                        </div>
                                    ))}
                                    {msg.generationCheck && <p role="status" className="text-xs mb-2">{msg.generationCheck}</p>}
                                    <div className="prose-sm">{renderMarkdown(msg.content)}</div>
                                </>
                            ) : (
                                <div className="whitespace-pre-wrap">{msg.content}</div>
                            )}
                        </div>

                        {/* User Message Action Buttons — Reuse Prompt & Undo */}
                        {msg.role === "user" && !isLoading && (
                            <div className="flex items-center gap-1 mt-1.5 mr-1 opacity-0 group-hover/msg:opacity-100 transition-opacity duration-200">
                                <button
                                    onClick={() => reusePrompt(msg.content)}
                                    className="px-2 py-1 rounded-md hover:bg-violet-500/15 text-[10px] text-violet-300/70 hover:text-violet-300 transition-colors flex items-center gap-1.5"
                                    title="ใช้พรอมต์นี้อีกครั้ง"
                                >
                                    <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15" /></svg>
                                    <span>Reuse</span>
                                </button>
                                {/* Only show Undo when the AI response actually wrote files */}
                                {assistantDidWriteFile(i) && (
                                    <button
                                        onClick={() => undoChanges(i)}
                                        className="px-2 py-1 rounded-md hover:bg-rose-500/15 text-[10px] text-rose-300/70 hover:text-rose-300 transition-colors flex items-center gap-1.5"
                                        title="ย้อนคืนไฟล์ — กลับไปก่อนส่งข้อความนี้"
                                    >
                                        <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M3 10h10a8 8 0 018 8v2M3 10l6 6m-6-6l6-6" /></svg>
                                        <span>Undo</span>
                                    </button>
                                )}
                            </div>
                        )}
                    </div>
                ))}

                {/* Streaming text */}
                {isLoading && streamingText && (
                    <div className="flex justify-start">
                        <div className="max-w-[90%] rounded-xl rounded-bl-sm px-4 py-3 text-sm leading-relaxed" style={{ backgroundColor: 'var(--bg-panel)', color: 'var(--text-primary)', border: '1px solid var(--border-color)' }}>
                            <div className="prose-sm">{renderMarkdown(streamingText)}</div>
                            <span className="inline-block w-1.5 h-4 animate-pulse ml-0.5 align-middle" style={{ backgroundColor: 'var(--accent)' }} />
                        </div>
                    </div>
                )}

                {/* Active tool indicators */}
                {activeTools.length > 0 && (
                    <div className="flex justify-start">
                        <div className="rounded-xl px-4 py-2 text-xs flex items-center gap-2" style={{ backgroundColor: 'var(--bg-hover)', border: '1px solid var(--border-color)', color: 'var(--text-muted)' }}>
                            <svg className="w-3 h-3 animate-spin" fill="none" viewBox="0 0 24 24" style={{ color: 'var(--accent)' }}>
                                <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4" />
                                <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z" />
                            </svg>
                            <span className="font-mono">{activeTools[activeTools.length - 1]}</span>
                        </div>
                    </div>
                )}

                {/* Loading indicator when no text yet */}
                {isLoading && !streamingText && activeTools.length === 0 && (
                    <div className="flex justify-start">
                        <div className="rounded-xl px-4 py-3" style={{ backgroundColor: 'var(--bg-hover)', border: '1px solid var(--border-color)' }}>
                            <div className="flex gap-1">
                                <div className="w-2 h-2 rounded-full animate-bounce" style={{ backgroundColor: 'var(--accent)', animationDelay: '0ms' }} />
                                <div className="w-2 h-2 rounded-full animate-bounce" style={{ backgroundColor: 'var(--accent)', animationDelay: '150ms' }} />
                                <div className="w-2 h-2 rounded-full animate-bounce" style={{ backgroundColor: 'var(--accent)', animationDelay: '300ms' }} />
                            </div>
                        </div>
                    </div>
                )}
            </div>

            {/* Input */}
            <div className="p-3 shrink-0" style={{ borderTop: '1px solid var(--border-color)', backgroundColor: 'var(--bg-sidebar)' }}>
                <div className="flex gap-2 items-end">
                    <textarea
                        ref={inputRef}
                        value={input}
                        onChange={(e) => setInput(e.target.value)}
                        onKeyDown={handleKeyDown}
                        placeholder="Ask about your code..."
                        rows={1}
                        className="flex-1 rounded-lg px-3 py-2 text-sm resize-none focus:outline-none transition-colors max-h-32 overflow-y-auto"
                        style={{ minHeight: "36px", backgroundColor: 'var(--bg-input)', border: '1px solid var(--border-color)', color: 'var(--text-primary)' }}
                    />
                    {isLoading ? (
                        <button
                            onClick={stopGeneration}
                            className="p-2 rounded-lg transition-all duration-200 bg-rose-600 hover:bg-rose-500 text-white shadow-lg shadow-rose-500/20 active:scale-95"
                            title="⏹️ หยุดการทำงาน"
                        >
                            <svg className="w-4 h-4" fill="currentColor" viewBox="0 0 24 24">
                                <rect x="6" y="6" width="12" height="12" rx="2" />
                            </svg>
                        </button>
                    ) : (
                        <button
                            onClick={() => sendMessage()}
                            disabled={!input.trim()}
                            className="p-2 rounded-lg transition-all duration-200 active:scale-95"
                            style={!input.trim()
                                ? { backgroundColor: 'var(--bg-hover)', color: 'var(--text-muted)', cursor: 'not-allowed' }
                                : { backgroundColor: 'var(--accent)', color: '#fff', boxShadow: '0 4px 12px var(--accent-glow)' }
                            }
                        >
                            <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 19l9 2-9-18-9 18 9-2zm0 0v-8" />
                            </svg>
                        </button>
                    )}
                </div>
                <p className="text-[10px] text-neutral-600 mt-1 ml-1">
                    Enter to send · Shift+Enter for new line
                </p>
            </div>
        </div>
    );
}

export default AiChat;
