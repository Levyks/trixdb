/*
 * Local MSVC cl.exe shim for BoltFFI 0.32.1 JVM packaging.
 *
 * BoltFFI links the Rust staticlib with /WHOLEARCHIVE:<staticlib>. When the
 * staticlib contains duplicate raw-dylib import objects from Rust std and
 * cargo's windows-link (upstream boltffi issue #1116), MSVC fails with LNK2005
 * on the duplicate import descriptors. This shim strips /WHOLEARCHIVE from
 * the compiler invocation, letting MSVC use ordinary archive resolution while
 * forwarding every other argument unchanged to the real cl.exe later in PATH.
 *
 * It is a local tooling workaround until BoltFFI removes /WHOLEARCHIVE.
 */
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <shellapi.h>
#include <stdio.h>
#include <wchar.h>

#pragma comment(lib, "shell32.lib")

typedef struct {
    wchar_t *data;
    size_t len;
    size_t cap;
} Buffer;

static int buffer_reserve(Buffer *b, size_t extra) {
    if (b->len + extra + 1 <= b->cap) return 1;
    size_t cap = b->cap ? b->cap * 2 : 512;
    while (cap < b->len + extra + 1) cap *= 2;
    wchar_t *next = (wchar_t *)realloc(b->data, cap * sizeof(wchar_t));
    if (!next) return 0;
    b->data = next;
    b->cap = cap;
    return 1;
}

static int buffer_append(Buffer *b, const wchar_t *text) {
    size_t n = wcslen(text);
    if (!buffer_reserve(b, n)) return 0;
    memcpy(b->data + b->len, text, n * sizeof(wchar_t));
    b->len += n;
    b->data[b->len] = L'\0';
    return 1;
}

static int buffer_append_char(Buffer *b, wchar_t ch) {
    if (!buffer_reserve(b, 1)) return 0;
    b->data[b->len++] = ch;
    b->data[b->len] = L'\0';
    return 1;
}

static void buffer_free(Buffer *b) {
    free(b->data);
    b->data = NULL;
    b->len = b->cap = 0;
}

static int equals_ignore_case(const wchar_t *a, const wchar_t *b) {
    return _wcsicmp(a, b) == 0;
}

static int has_prefix_ignore_case(const wchar_t *text, const wchar_t *prefix) {
    size_t n = wcslen(prefix);
    return _wcsnicmp(text, prefix, n) == 0;
}

static int path_exists(const wchar_t *path) {
    DWORD attrs = GetFileAttributesW(path);
    return attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY);
}

static void directory_of(const wchar_t *path, wchar_t *dir, size_t dir_cap) {
    wcsncpy(dir, path, dir_cap - 1);
    dir[dir_cap - 1] = L'\0';
    wchar_t *slash = wcsrchr(dir, L'\\');
    if (!slash) slash = wcsrchr(dir, L'/');
    if (slash) *slash = L'\0';
}

static int find_real_cl(wchar_t *result, size_t result_cap) {
    wchar_t self[MAX_PATH];
    if (!GetModuleFileNameW(NULL, self, MAX_PATH)) return 0;
    wchar_t self_dir[MAX_PATH];
    directory_of(self, self_dir, MAX_PATH);

    DWORD path_len = GetEnvironmentVariableW(L"PATH", NULL, 0);
    if (!path_len) return 0;
    wchar_t *path = (wchar_t *)malloc((path_len + 1) * sizeof(wchar_t));
    if (!path) return 0;
    if (!GetEnvironmentVariableW(L"PATH", path, path_len + 1)) {
        free(path);
        return 0;
    }

    int found = 0;
    wchar_t *cursor = path;
    while (*cursor) {
        wchar_t *sep = wcschr(cursor, L';');
        if (sep) *sep = L'\0';
        if (*cursor) {
            wchar_t dir[MAX_PATH * 2];
            wcsncpy(dir, cursor, MAX_PATH * 2 - 1);
            dir[MAX_PATH * 2 - 1] = L'\0';
            size_t len = wcslen(dir);
            if (len > 0 && dir[len - 1] != L'\\' && dir[len - 1] != L'/') {
                wcsncat(dir, L"\\", MAX_PATH * 2 - wcslen(dir) - 1);
            }
            wchar_t candidate[MAX_PATH * 2 + 16];
            _snwprintf(candidate, MAX_PATH * 2 + 15, L"%scl.exe", dir);
            if (!equals_ignore_case(candidate, self) && path_exists(candidate)) {
                wcsncpy(result, candidate, result_cap - 1);
                result[result_cap - 1] = L'\0';
                found = 1;
                break;
            }
        }
        if (!sep) break;
        cursor = sep + 1;
    }
    free(path);
    return found;
}

static int append_quoted(Buffer *b, const wchar_t *arg) {
    if (!buffer_append_char(b, L'"')) return 0;
    size_t backslashes = 0;
    for (const wchar_t *p = arg; *p; ++p) {
        if (*p == L'\\') {
            backslashes++;
        } else if (*p == L'"') {
            for (size_t i = 0; i < backslashes * 2 + 1; ++i) {
                if (!buffer_append_char(b, L'\\')) return 0;
            }
            backslashes = 0;
            if (!buffer_append_char(b, L'"')) return 0;
        } else {
            for (size_t i = 0; i < backslashes; ++i) {
                if (!buffer_append_char(b, L'\\')) return 0;
            }
            backslashes = 0;
            if (!buffer_append_char(b, *p)) return 0;
        }
    }
    for (size_t i = 0; i < backslashes * 2; ++i) {
        if (!buffer_append_char(b, L'\\')) return 0;
    }
    return buffer_append_char(b, L'"');
}

int wmain(int argc, wchar_t **argv) {
    wchar_t real_cl[MAX_PATH * 2];
    if (!find_real_cl(real_cl, MAX_PATH * 2)) {
        fwprintf(stderr, L"cl-shim: real cl.exe not found in PATH\n");
        return 9009;
    }

    Buffer command = {0};
    if (!append_quoted(&command, real_cl)) return 1;
    for (int i = 1; i < argc; ++i) {
        if (has_prefix_ignore_case(argv[i], L"/WHOLEARCHIVE:")
                || has_prefix_ignore_case(argv[i], L"-WHOLEARCHIVE:")) {
            // Convert /WHOLEARCHIVE:<lib> into an ordinary archive input.
            const wchar_t *library = argv[i] + 14;
            if (*library) {
                if (!buffer_append_char(&command, L' ') || !append_quoted(&command, library)) {
                    buffer_free(&command);
                    return 1;
                }
            }
            continue;
        }
        if (!buffer_append_char(&command, L' ') || !append_quoted(&command, argv[i])) {
            buffer_free(&command);
            return 1;
        }
    }

    STARTUPINFOW startup;
    PROCESS_INFORMATION process;
    ZeroMemory(&startup, sizeof(startup));
    ZeroMemory(&process, sizeof(process));
    startup.cb = sizeof(startup);
    BOOL ok = CreateProcessW(
        real_cl,
        command.data,
        NULL,
        NULL,
        TRUE,
        0,
        NULL,
        NULL,
        &startup,
        &process);
    buffer_free(&command);
    if (!ok) {
        fwprintf(stderr, L"cl-shim: CreateProcessW failed for real cl.exe (%lu)\n", GetLastError());
        return 1;
    }
    WaitForSingleObject(process.hProcess, INFINITE);
    DWORD exit_code = 1;
    GetExitCodeProcess(process.hProcess, &exit_code);
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    return (int)exit_code;
}
