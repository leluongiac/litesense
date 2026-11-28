local micro = import("micro")
local buffer = import("micro/buffer")
local config = import("micro/config")
local shell = import("micro/shell")
local util = import("micro/util")

local function file_exists(path)
    local f = io.open(path, "rb")
    if f then
        f:close()
        return true
    end
    return false
end

local function resolve_bin()
    local home = os.getenv("HOME") or ""
    local candidates = {}
    if home ~= "" then
        candidates[#candidates + 1] = home .. "/.local/bin/litesense"
        candidates[#candidates + 1] = home .. "/.cargo/bin/litesense"
    end
    candidates[#candidates + 1] = "/usr/local/bin/litesense"
    candidates[#candidates + 1] = "/usr/bin/litesense"

    for _, path in ipairs(candidates) do
        if file_exists(path) then
            return path
        end
    end
    return "litesense"
end

local BIN = resolve_bin()

local job = nil
local req_id = 0
local latest_complete_id = 0
local latest_complete_path = ""
local latest_complete_line = -1
local latest_items = {}
local showing_info = false
local stdout_buf = ""

-- ==========================================
-- Minimal JSON implementation (pure Lua, zero dependencies)
-- ==========================================

local function json_escape(s)
    local out = {}
    for i = 1, #s do
        local c = s:sub(i, i)
        local b = string.byte(c)
        if c == '"' then
            out[#out + 1] = '\\"'
        elseif c == "\\" then
            out[#out + 1] = "\\\\"
        elseif c == "\n" then
            out[#out + 1] = "\\n"
        elseif c == "\r" then
            out[#out + 1] = "\\r"
        elseif c == "\t" then
            out[#out + 1] = "\\t"
        elseif b < 32 then
            out[#out + 1] = string.format("\\u%04x", b)
        else
            out[#out + 1] = c
        end
    end
    return '"' .. table.concat(out) .. '"'
end

local function json_decode(str)
    local pos = 1
    local len = #str

    local function skip_ws()
        while pos <= len do
            local b = str:byte(pos)
            if b == 32 or b == 9 or b == 10 or b == 13 then
                pos = pos + 1
            else
                break
            end
        end
    end

    local parse_value

    local function parse_string()
        pos = pos + 1 -- Skip the opening quote.
        local res = {}
        while pos <= len do
            local c = str:sub(pos, pos)
            if c == '"' then
                pos = pos + 1
                return table.concat(res)
            elseif c == "\\" then
                pos = pos + 1
                local esc = str:sub(pos, pos)
                if esc == '"' or esc == "\\" or esc == "/" then
                    res[#res + 1] = esc
                elseif esc == "n" then
                    res[#res + 1] = "\n"
                elseif esc == "r" then
                    res[#res + 1] = "\r"
                elseif esc == "t" then
                    res[#res + 1] = "\t"
                elseif esc == "b" then
                    res[#res + 1] = "\b"
                elseif esc == "f" then
                    res[#res + 1] = "\f"
                elseif esc == "u" then
                    local hex = str:sub(pos + 1, pos + 4)
                    local code = tonumber(hex, 16) or 32
                    if code < 128 then
                        res[#res + 1] = string.char(code)
                    else
                        res[#res + 1] = "?"
                    end
                    pos = pos + 4
                end
                pos = pos + 1
            else
                res[#res + 1] = c
                pos = pos + 1
            end
        end
        return nil
    end

    local function parse_number()
        local s = str:match("^-?%d+%.?%d*[eE]?[+-]?%d*", pos)
        if not s then return nil end
        pos = pos + #s
        return tonumber(s)
    end

    local function parse_array()
        pos = pos + 1 -- Skip the opening bracket.
        local arr = {}
        skip_ws()
        if str:sub(pos, pos) == "]" then
            pos = pos + 1
            return arr
        end
        while pos <= len do
            skip_ws()
            arr[#arr + 1] = parse_value()
            skip_ws()
            local c = str:sub(pos, pos)
            if c == "]" then
                pos = pos + 1
                return arr
            elseif c == "," then
                pos = pos + 1
            else
                return nil
            end
        end
        return nil
    end

    local function parse_object()
        pos = pos + 1 -- Skip the opening brace.
        local obj = {}
        skip_ws()
        if str:sub(pos, pos) == "}" then
            pos = pos + 1
            return obj
        end
        while pos <= len do
            skip_ws()
            if str:sub(pos, pos) ~= '"' then return nil end
            local k = parse_string()
            if not k then return nil end
            skip_ws()
            if str:sub(pos, pos) ~= ":" then return nil end
            pos = pos + 1
            skip_ws()
            obj[k] = parse_value()
            skip_ws()
            local c = str:sub(pos, pos)
            if c == "}" then
                pos = pos + 1
                return obj
            elseif c == "," then
                pos = pos + 1
            else
                return nil
            end
        end
        return nil
    end

    parse_value = function()
        skip_ws()
        local c = str:sub(pos, pos)
        if c == '"' then
            return parse_string()
        elseif c == "{" then
            return parse_object()
        elseif c == "[" then
            return parse_array()
        elseif c == "t" and str:sub(pos, pos + 3) == "true" then
            pos = pos + 4
            return true
        elseif c == "f" and str:sub(pos, pos + 4) == "false" then
            pos = pos + 5
            return false
        elseif c == "n" and str:sub(pos, pos + 3) == "null" then
            pos = pos + 4
            return nil
        else
            return parse_number()
        end
    end

    local ok, val = pcall(parse_value)
    if ok then return val end
    return nil
end

-- ==========================================
-- Buffer and cursor helpers
-- ==========================================

local function is_python_buf(buf)
    if not buf then return false end
    if buf:FileType() == "python" then return true end
    local path = buf.Path or ""
    return path:sub(-3) == ".py"
end

local function buf_path(buf)
    if buf.AbsPath and buf.AbsPath ~= "" then
        return buf.AbsPath
    end
    if buf.Path and buf.Path ~= "" then
        return buf.Path
    end
    return "untitled.py"
end

local function rune_to_byte_offset(line, target_rune)
    local i = 1
    local runes = 0
    local len = #line
    while i <= len and runes < target_rune do
        local b = line:byte(i)
        if b < 128 then
            i = i + 1
        elseif b < 224 then
            i = i + 2
        elseif b < 240 then
            i = i + 3
        else
            i = i + 4
        end
        runes = runes + 1
    end
    return i - 1
end

local function get_char_and_prefix_before_cursor(bp)
    local c = bp.Buf:GetActiveCursor()
    local line = bp.Buf:Line(c.Loc.Y)
    local byte_end = rune_to_byte_offset(line, c.Loc.X)
    local before = line:sub(1, byte_end)
    local last_char = before:sub(-1)
    local prefix = before:match("([%w_]+)$") or ""
    return last_char, prefix, c.Loc.Y
end

local function clear_info()
    if showing_info then
        micro.InfoBar():Reset()
        showing_info = false
    end
end

-- Prepare completion and suggestion lists from Core results (supports prefix and fuzzy matching).
local function prepare_completions(items, prefix)
    local suggestions = {}
    local all_match_prefix = true

    for _, item in ipairs(items) do
        local label = item.label
        if type(label) == "string" and label ~= "" then
            suggestions[#suggestions + 1] = label
            if prefix ~= "" and label:sub(1, #prefix) ~= prefix then
                all_match_prefix = false
            end
        end
    end

    local completions = {}
    if prefix ~= "" and all_match_prefix then
        for i, label in ipairs(suggestions) do
            completions[i] = label:sub(#prefix + 1)
        end
        return completions, suggestions, false
    end

    for i, label in ipairs(suggestions) do
        completions[i] = label
    end
    return completions, suggestions, (#prefix > 0)
end

-- ==========================================
-- LiteSense Core communication
-- ==========================================

local function show_passive_hints()
    local bp = micro.CurPane()
    if not bp or not bp.Buf then return end
    if buf_path(bp.Buf) ~= latest_complete_path then return end

    local last_char, prefix, line_y = get_char_and_prefix_before_cursor(bp)
    if line_y ~= latest_complete_line then
        clear_info()
        return
    end
    if prefix == "" and last_char ~= "." then
        clear_info()
        return
    end

    local _, suggestions = prepare_completions(latest_items, prefix)
    if #suggestions == 0 then
        clear_info()
        return
    end

    local preview = {}
    local max_show = math.min(#suggestions, 8)
    for i = 1, max_show do
        preview[i] = suggestions[i]
    end
    local suffix = (#suggestions > max_show) and " | ..." or ""

    micro.InfoBar():Message("LiteSense: " .. table.concat(preview, " | ") .. suffix)
    showing_info = true
end

local function handle_line(line)
    if line == "" then return end
    local resp = json_decode(line)
    if type(resp) ~= "table" then return end
    if resp.id ~= latest_complete_id then return end
    if type(resp.items) ~= "table" then return end

    latest_items = resp.items
    show_passive_hints()
end

local function on_stdout(out)
    stdout_buf = stdout_buf .. out
    while true do
        local nl = stdout_buf:find("\n", 1, true)
        if not nl then break end
        local line = stdout_buf:sub(1, nl - 1):gsub("\r$", "")
        stdout_buf = stdout_buf:sub(nl + 1)
        handle_line(line)
    end
end

local function on_stderr(_) end

local function on_exit(_)
    job = nil
end

local function start_core()
    if job ~= nil then return true end
    stdout_buf = ""
    local ok, j = pcall(shell.JobStart, BIN, on_stdout, on_stderr, on_exit)
    if ok and j ~= nil then
        job = j
        return true
    end
    return false
end

local function next_id()
    req_id = req_id + 1
    return req_id
end

local function send_json(str)
    if job == nil and not start_core() then return end
    shell.JobSend(job, str .. "\n")
end

local function request_complete(bp)
    local path = buf_path(bp.Buf)
    local content = util.String(bp.Buf:Bytes())
    local c = bp.Buf:GetActiveCursor()

    local uid = next_id()
    local update_msg = string.format(
        '{"id":%d,"cmd":"update","file":%s,"content":%s}',
        uid, json_escape(path), json_escape(content)
    )
    send_json(update_msg)

    local cid = next_id()
    latest_complete_id = cid
    latest_complete_path = path
    latest_complete_line = c.Loc.Y

    local complete_msg = string.format(
        '{"id":%d,"cmd":"complete","file":%s,"line":%d,"col":%d}',
        cid, json_escape(path), c.Loc.Y, c.Loc.X
    )
    send_json(complete_msg)
end

-- ==========================================
-- Micro hooks and Tab action
-- ==========================================

function init()
    start_core()
    config.TryBindKey("Tab", "lua:litesense.tab_complete|Autocomplete|IndentSelection|InsertTab", true)
end

function tab_complete(bp)
    if not bp or not bp.Buf then return false end
    if not is_python_buf(bp.Buf) then return false end
    if bp.Buf.HasSuggestions then return false end

    if buf_path(bp.Buf) ~= latest_complete_path then return false end

    local last_char, prefix, line_y = get_char_and_prefix_before_cursor(bp)
    if line_y ~= latest_complete_line then return false end
    if prefix == "" and last_char ~= "." then return false end

    local completions, suggestions, need_delete_prefix = prepare_completions(latest_items, prefix)
    if #suggestions == 0 then return false end

    if need_delete_prefix then
        local c = bp.Buf:GetActiveCursor()
        local start_loc = buffer.Loc(c.Loc.X - #prefix, c.Loc.Y)
        local end_loc = buffer.Loc(c.Loc.X, c.Loc.Y)
        bp.Buf:Remove(start_loc, end_loc)
    end

    showing_info = false
    bp.Buf:Autocomplete(function(_)
        return completions, suggestions
    end)
    return true
end

function onRune(bp, r)
    if not is_python_buf(bp.Buf) then return end
    if not r:match("^[%w_%.]$") then
        latest_items = {}
        clear_info()
        return
    end
    request_complete(bp)
end

function onBackspace(bp)
    if not is_python_buf(bp.Buf) then return end
    local last_char, prefix = get_char_and_prefix_before_cursor(bp)
    if prefix == "" and last_char ~= "." then
        latest_items = {}
        clear_info()
        return
    end
    request_complete(bp)
end
