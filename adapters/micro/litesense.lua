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

local OPEN_PAIRS = {
    ["("] = ")",
    ["["] = "]",
    ["{"] = "}",
    ['"'] = '"',
    ["'"] = "'",
}

local CLOSE_PAIRS = {
    [")"] = true,
    ["]"] = true,
    ["}"] = true,
    ['"'] = true,
    ["'"] = true,
}

local COLON_INDENT_FILETYPES = {
    python = true,
    yaml = true,
}

local job = nil
local req_id = 0
local latest_complete_id = 0
local latest_complete_path = ""
local latest_complete_line = -1
local latest_items = {}
local showing_info = false
local stdout_buf = ""
local cycle_state = nil

-- ==========================================
-- Minimal JSON encoder/decoder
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
        pos = pos + 1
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
        pos = pos + 1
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
        pos = pos + 1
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
-- Buffer & Cursor Helpers
-- ==========================================

local function buf_path(buf)
    if buf.AbsPath and buf.AbsPath ~= "" then
        return buf.AbsPath
    end
    if buf.Path and buf.Path ~= "" then
        return buf.Path
    end
    return "untitled"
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

local function get_cursor_context(bp)
    local c = bp.Buf:GetActiveCursor()
    local line = bp.Buf:Line(c.Loc.Y)
    local byte_end = rune_to_byte_offset(line, c.Loc.X)
    local before = line:sub(1, byte_end)
    local after = line:sub(byte_end + 1)
    local prev_ch = before:sub(-1)
    local next_ch = after:sub(1, 1)
    local prefix = before:match("([%w_]+)$") or ""
    return c, line, before, after, prev_ch, next_ch, prefix
end

local function get_indent_unit(buf)
    local use_spaces = buf.Settings["tabstospaces"]
    local tabsize = math.floor(tonumber(buf.Settings["tabsize"]) or 4)
    if use_spaces == false then
        return "\t"
    end
    return string.rep(" ", tabsize)
end

local function should_indent_after_line(line, filetype)
    local in_quote = nil
    local escaped = false
    local code_end = #line

    for i = 1, #line do
        local ch = line:sub(i, i)
        if escaped then
            escaped = false
        elseif ch == "\\" then
            escaped = true
        elseif in_quote then
            if ch == in_quote then
                in_quote = nil
            end
        else
            if ch == '"' or ch == "'" then
                in_quote = ch
            elseif ch == "#" or (ch == "/" and line:sub(i + 1, i + 1) == "/") then
                code_end = i - 1
                break
            end
        end
    end

    local trimmed = line:sub(1, code_end):gsub("%s+$", "")
    local last = trimmed:sub(-1)
    if last == "{" then
        return true
    end
    if last == ":" and COLON_INDENT_FILETYPES[filetype] then
        return true
    end
    return false
end

local function clear_info()
    if showing_info then
        micro.InfoBar():Reset()
        showing_info = false
    end
end

local function should_add_parens(item, next_ch)
    if next_ch == "(" then
        return false
    end
    return item.kind == "function" or item.kind == "method" or item.kind == "builtin"
end

local function render_cycle_bar(items, active_idx)
    local preview = {}
    local max_show = math.min(#items, 8)
    for i = 1, max_show do
        if i == active_idx then
            preview[i] = "[" .. items[i].label .. "]"
        else
            preview[i] = items[i].label
        end
    end
    local suffix = (#items > max_show) and " | ..." or ""
    micro.InfoBar():Message("LiteSense: " .. table.concat(preview, " | ") .. suffix)
    showing_info = true
end

-- ==========================================
-- LiteSense Core IPC
-- ==========================================

local function show_passive_hints()
    local bp = micro.CurPane()
    if not bp or not bp.Buf then return end
    if buf_path(bp.Buf) ~= latest_complete_path then return end

    local c, _, _, _, prev_ch, _, prefix = get_cursor_context(bp)
    if c.Loc.Y ~= latest_complete_line then
        clear_info()
        return
    end
    if prefix == "" and prev_ch ~= "." then
        clear_info()
        return
    end

    if #latest_items == 0 then
        clear_info()
        return
    end

    local preview = {}
    local max_show = math.min(#latest_items, 8)
    for i = 1, max_show do
        preview[i] = latest_items[i].label
    end
    local suffix = (#latest_items > max_show) and " | ..." or ""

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
-- Completion Insertion & Cycling
-- ==========================================

local function apply_completion_item(bp, item, start_x, line_y, add_parens)
    local text = add_parens and (item.label .. "()") or item.label
    bp.Buf:Insert(buffer.Loc(start_x, line_y), text)

    local c = bp.Buf:GetActiveCursor()
    local cursor_x = add_parens and (start_x + #item.label + 1) or (start_x + #item.label)
    local end_x = start_x + #text
    c:GotoLoc(buffer.Loc(cursor_x, line_y))
    return cursor_x, end_x
end

function tab_complete(bp)
    if not bp or not bp.Buf then return false end

    local c = bp.Buf:GetActiveCursor()

    if cycle_state ~= nil then
        if c.Loc.Y == cycle_state.line_y and c.Loc.X == cycle_state.cursor_x then
            bp.Buf:Remove(
                buffer.Loc(cycle_state.start_x, cycle_state.line_y),
                buffer.Loc(cycle_state.end_x, cycle_state.line_y)
            )
            local next_idx = (cycle_state.idx % #cycle_state.items) + 1
            local item = cycle_state.items[next_idx]
            local add_parens = should_add_parens(item, cycle_state.next_ch)
            local cursor_x, end_x = apply_completion_item(
                bp,
                item,
                cycle_state.start_x,
                cycle_state.line_y,
                add_parens
            )
            cycle_state.idx = next_idx
            cycle_state.cursor_x = cursor_x
            cycle_state.end_x = end_x
            render_cycle_bar(cycle_state.items, next_idx)
            return true
        else
            cycle_state = nil
        end
    end

    if buf_path(bp.Buf) ~= latest_complete_path then return false end

    local _, _, _, _, prev_ch, next_ch, prefix = get_cursor_context(bp)
    if c.Loc.Y ~= latest_complete_line then return false end
    if prefix == "" and prev_ch ~= "." then return false end
    if #latest_items == 0 then return false end

    local start_x = c.Loc.X - #prefix
    local line_y = c.Loc.Y

    if #prefix > 0 then
        bp.Buf:Remove(buffer.Loc(start_x, line_y), buffer.Loc(c.Loc.X, line_y))
    end

    local first_item = latest_items[1]
    local add_parens = should_add_parens(first_item, next_ch)
    local cursor_x, end_x = apply_completion_item(bp, first_item, start_x, line_y, add_parens)

    if #latest_items > 1 then
        cycle_state = {
            items = latest_items,
            idx = 1,
            start_x = start_x,
            end_x = end_x,
            cursor_x = cursor_x,
            line_y = line_y,
            next_ch = next_ch,
        }
        render_cycle_bar(latest_items, 1)
    else
        cycle_state = nil
        clear_info()
    end

    return true
end

-- ==========================================
-- Micro Hooks
-- ==========================================

function init()
    start_core()
    config.TryBindKey("Tab", "lua:litesense.tab_complete|Autocomplete|IndentSelection|InsertTab", true)
end

function preRune(bp, r)
    cycle_state = nil
    if not bp or not bp.Buf then return true end

    local c, _, _, _, prev_ch, next_ch, _ = get_cursor_context(bp)

    if CLOSE_PAIRS[r] and next_ch == r then
        c:GotoLoc(buffer.Loc(c.Loc.X + 1, c.Loc.Y))
        return false
    end

    local close_ch = OPEN_PAIRS[r]
    if close_ch then
        if prev_ch == "\\" then
            return true
        end
        if r == "'" and prev_ch:match("[%w_]") then
            return true
        end
        if (r == '"' or r == "'") and next_ch:match("[%w_]") then
            return true
        end
        if (r == "(" or r == "[" or r == "{") and next_ch ~= "" and not next_ch:match("[%s%)%]%},:]") then
            return true
        end

        local cx, cy = c.Loc.X, c.Loc.Y
        bp.Buf:Insert(buffer.Loc(cx, cy), r .. close_ch)
        c:GotoLoc(buffer.Loc(cx + 1, cy))
        return false
    end

    return true
end

function onRune(bp, r)
    if not bp or not bp.Buf then return end
    if not r:match("^[%w_%.]$") then
        latest_items = {}
        clear_info()
        return
    end
    request_complete(bp)
end

function preBackspace(bp)
    cycle_state = nil
    if not bp or not bp.Buf then return true end

    local c, _, _, _, prev_ch, next_ch, _ = get_cursor_context(bp)
    if c:HasSelection() then return true end

    if prev_ch ~= "" and OPEN_PAIRS[prev_ch] == next_ch then
        local cx, cy = c.Loc.X, c.Loc.Y
        bp.Buf:Remove(buffer.Loc(cx - 1, cy), buffer.Loc(cx + 1, cy))
        return false
    end

    return true
end

function onBackspace(bp)
    if not bp or not bp.Buf then return end
    local _, _, _, _, prev_ch, _, prefix = get_cursor_context(bp)
    if prefix == "" and prev_ch ~= "." then
        latest_items = {}
        clear_info()
        return
    end
    request_complete(bp)
end

function preInsertNewline(bp)
    cycle_state = nil
    latest_items = {}
    clear_info()

    if not bp or not bp.Buf then return true end

    local c, line, _, _, prev_ch, next_ch, _ = get_cursor_context(bp)
    if (prev_ch == "(" and next_ch == ")")
        or (prev_ch == "[" and next_ch == "]")
        or (prev_ch == "{" and next_ch == "}")
    then
        local base_indent = line:match("^(%s*)") or ""
        local unit = get_indent_unit(bp.Buf)
        local cx, cy = c.Loc.X, c.Loc.Y
        local inner = "\n" .. base_indent .. unit
        local outer = "\n" .. base_indent
        bp.Buf:Insert(buffer.Loc(cx, cy), inner .. outer)
        c:GotoLoc(buffer.Loc(#base_indent + #unit, cy + 1))
        return false
    end

    return true
end

function onInsertNewline(bp)
    if not bp or not bp.Buf then return end

    local c = bp.Buf:GetActiveCursor()
    if c.Loc.Y == 0 then return end

    local prev_line = bp.Buf:Line(c.Loc.Y - 1)
    if should_indent_after_line(prev_line, bp.Buf:FileType()) then
        local unit = get_indent_unit(bp.Buf)
        local cx, cy = c.Loc.X, c.Loc.Y
        bp.Buf:Insert(buffer.Loc(cx, cy), unit)
        c:GotoLoc(buffer.Loc(cx + #unit, cy))
    end
end