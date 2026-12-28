/* Exercise the actual Windows sender and listener without reading or changing
 * the desktop clipboard. The caller supplies an isolated folder. */
#define CINTERFACE
#define COBJMACROS
#include <ole2.h>
#include <shlobj.h>
#include <windows.h>
#include <stdio.h>
#include <assert.h>

static BOOL enumeration_error, reject_listener, clipboard_open, file_available, sequence_changes;
static int clears, lists;
static DWORD mock_sequence = 1;
static HRESULT owner = S_OK;
static HRESULT publish = S_OK;

static BOOL open_clipboard(void)
{
	if (sequence_changes)
		mock_sequence++;
	return clipboard_open;
}

static BOOL WINAPI next_file(HANDLE search, LPWIN32_FIND_DATAW entry)
{
	if (enumeration_error)
	{
		SetLastError(ERROR_READ_FAULT);
		return FALSE;
	}
	return FindNextFileW(search, entry);
}

/* A shell-backed share can return the first file before any dot entry. */
static HANDLE WINAPI first_file(LPCWSTR path, LPWIN32_FIND_DATAW entry)
{
	HANDLE search = FindFirstFileW(path, entry);
	if (search != INVALID_HANDLE_VALUE)
	{
		while (!wcscmp(entry->cFileName, L".") || !wcscmp(entry->cFileName, L".."))
		{
			if (!FindNextFileW(search, entry))
			{
				FindClose(search);
				SetLastError(ERROR_FILE_NOT_FOUND);
				return INVALID_HANDLE_VALUE;
			}
		}
	}
	return search;
}

static BOOL WINAPI listener(HWND hwnd)
{
	(void)hwnd;
	return !reject_listener;
}

static FARPROC WINAPI lookup(HMODULE module, LPCSTR name)
{
	if (!strcmp(name, "AddClipboardFormatListener") || !strcmp(name, "RemoveClipboardFormatListener"))
		return (FARPROC)listener;
	return GetProcAddress(module, name);
}

#define FindFirstFileW first_file
#define FindNextFileW next_file
#define GetProcAddress lookup
#define IsClipboardFormatAvailable(format) ((format) == CF_HDROP && file_available)
#define OpenClipboard(hwnd) open_clipboard()
#define CloseClipboard() TRUE
#define GetClipboardOwner() ((HWND)INVALID_HANDLE_VALUE)
#define EmptyClipboard() (++clears, TRUE)
#define OleGetClipboard(dest) E_FAIL
#define OleSetClipboard(object) publish
#define OleIsCurrentClipboard(object) owner
#define GetClipboardSequenceNumber() mock_sequence
#include "../src/windows/wf_cliprdr.c"

static UINT status;
static BYTE seen[16];
static DWORD delivered;

static UINT collect(CliprdrClientContext *ctx, const CLIPRDR_FILE_CONTENTS_RESPONSE *response)
{
	(void)ctx;
	status = response->msgFlags;
	delivered = response->cbRequested;
	assert(delivered <= sizeof(seen));
	if (delivered)
		CopyMemory(seen, response->requestedData, delivered);
	return CHANNEL_RC_OK;
}

static void verify_files(const WCHAR *dir)
{
	wfClipboard sender = {0};
	CliprdrClientContext ctx = {0};
	CLIPRDR_FILE_CONTENTS_REQUEST request = {0};
	FILEGROUPDESCRIPTORW desc = {0};
	WCHAR path[MAX_PATH];
	HANDLE file;
	DWORD written;
	BOOL ok;
	ctx.Custom = &sender;
	ctx.ClientFileContentsResponse = collect;
	sender.context = &ctx;
	sender.data_obj_mutex = CreateMutex(NULL, FALSE, NULL);
	assert(sender.data_obj_mutex);
	assert(SUCCEEDED(StringCchPrintfW(path, MAX_PATH, L"%ls\\first.txt", dir)));

	file = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
	assert(file != INVALID_HANDLE_VALUE);
	assert(WriteFile(file, "first", 5, &written, NULL) && written == 5);
	CloseHandle(file);
	clear_file_array(&sender);
	assert(wf_cliprdr_traverse_directory(&sender, dir, wcslen(dir) + 1));
	assert(sender.nFiles == 1);
	assert(!wcscmp(sender.fileDescriptor[0]->cFileName, L"first.txt"));
	desc.cItems = 1;
	desc.fgd[0] = *sender.fileDescriptor[0];
	sender.file_list_id = wf_cliprdr_file_list_id((BYTE *)&desc, sizeof(desc));
	assert(wf_cliprdr_remember_served_file_list(&sender, 7, &desc, sizeof(desc)));
	clear_file_array(&sender);

	request.connID = 7;
	request.dwFlags = FILECONTENTS_SIZE;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK);
	assert(status == CB_RESPONSE_OK && delivered == sizeof(UINT64) && seen[0] == 5);
	request.dwFlags = FILECONTENTS_RANGE;
	request.cbRequested = 3;
	request.nPositionLow = 1;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK);
	assert(status == CB_RESPONSE_OK && delivered == 3 && memcmp(seen, "irs", 3) == 0);
	request.haveClipDataId = TRUE;
	request.clipDataId = sender.file_list_id;
	request.connID = 8;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) != CHANNEL_RC_OK);
	assert(status == CB_RESPONSE_FAIL && !delivered);
	request.connID = 7;
	sender.file_list_id++;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK);
	assert(delivered == 3 && memcmp(seen, "irs", 3) == 0);

	/* Connection 7 selected A then B. Sending A to 8 must not switch 7 back to A. */
	for (int i = 0; i < 2; i++)
	{
		FILEGROUPDESCRIPTORW copy = desc;
		assert(wf_cliprdr_traverse_directory(&sender, dir, wcslen(dir) + 1));
		if (i == 0)
			copy.fgd[0].nFileSizeLow = 9;
		sender.file_list_id = wf_cliprdr_file_list_id((BYTE *)&copy, sizeof(copy));
		assert(wf_cliprdr_remember_served_file_list(&sender, 7 + i, &copy, sizeof(copy)));
		clear_file_array(&sender);
	}
	request.haveClipDataId = FALSE;
	request.dwFlags = FILECONTENTS_SIZE;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK && seen[0] == 9);
	request.connID = 8;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK && seen[0] == 5);
	wf_cliprdr_forget_recipient(&sender, 8);
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) != CHANNEL_RC_OK);
	request.haveClipDataId = TRUE;
	request.dwFlags = FILECONTENTS_RANGE;
	request.connID = 7;
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) == CHANNEL_RC_OK && delivered == 3);

	file = CreateFileW(path, GENERIC_WRITE, 0, NULL, TRUNCATE_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
	assert(file != INVALID_HANDLE_VALUE);
	assert(WriteFile(file, "second", 6, &written, NULL) && written == 6);
	CloseHandle(file);
	assert(wf_cliprdr_server_file_contents_request(&ctx, &request) != CHANNEL_RC_OK);
	assert(status == CB_RESPONSE_FAIL && !delivered);
	enumeration_error = TRUE;
	ok = wf_cliprdr_traverse_directory(&sender, dir, wcslen(dir) + 1);
	assert(!ok);
	clear_file_array(&sender);
	wf_cliprdr_forget_served_file_lists(&sender);
	CloseHandle(sender.data_obj_mutex);
	assert(DeleteFileW(path));
}

static UINT advertise(CliprdrClientContext *ctx, const CLIPRDR_FORMAT_LIST *formats)
{
	(void)ctx;
	assert(formats->numFormats == 2);
	assert(!strcmp(formats->formats[0].formatName, "FileGroupDescriptorW"));
	assert(!strcmp(formats->formats[1].formatName, "FileContents"));
	lists++;
	return CHANNEL_RC_OK;
}

static void verify_ownership(void)
{
	CliprdrClientContext ctx = {0};
	wfClipboard *c;
	IDataObject *old;
	FORMATETC fmt = {0};
	STGMEDIUM medium = {0};
	ctx.ClientFormatList = advertise;
	assert(init_cliprdr(&ctx));
	c = ctx.Custom;
	file_available = TRUE;
	assert(cliprdr_send_format_list(c, 0) == ERROR_SUCCESS && !lists);
	clipboard_open = TRUE;
	assert(cliprdr_send_format_list(c, 0) == CHANNEL_RC_OK && lists == 1);
	file_available = FALSE;

	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_EMPTYCLIPBOARD, 1);
	assert(!clears);
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_SETCLIPBOARD, 1);
	assert(c->data_obj);
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_EMPTYCLIPBOARD, 2);
	assert(c->data_obj && !clears);
	owner = S_FALSE;
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_EMPTYCLIPBOARD, 1);
	assert(!c->data_obj && !clears);
	owner = S_OK;
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_SETCLIPBOARD, 1);
	sequence_changes = TRUE;
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_EMPTYCLIPBOARD, 1);
	assert(!c->data_obj && !clears);
	sequence_changes = FALSE;

	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_SETCLIPBOARD, 1);
	old = c->data_obj;
	IDataObject_AddRef(old);
	publish = E_FAIL;
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_SETCLIPBOARD, 2);
	assert(c->data_obj == old);
	publish = S_OK;
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_EMPTYCLIPBOARD, 1);
	SendMessage(c->hwnd, WM_CLIPRDR_MESSAGE, OLE_SETCLIPBOARD, 2);
	assert(clears == 1 && ((CliprdrDataObject *)c->data_obj)->m_connID == 2);
	assert(IDataObject_GetData(old, &fmt, &medium) == E_UNEXPECTED);
	assert(IDataObject_GetData(c->data_obj, &fmt, &medium) == DV_E_FORMATETC);
	IDataObject_Release(old);
	assert(uninit_cliprdr(&ctx) && clears == 2);
	clipboard_open = FALSE;
}

static UINT delayed_read(CliprdrClientContext *ctx, const CLIPRDR_FILE_CONTENTS_REQUEST *request)
{
	static UINT32 previous;
	CLIPRDR_FILE_CONTENTS_RESPONSE response = {0};
	if (!previous)
	{
		previous = request->streamId;
		return ERROR_TIMEOUT;
	}
	assert(request->streamId != previous);
	response.connID = request->connID;
	response.streamId = previous;
	response.msgFlags = CB_RESPONSE_OK;
	response.requestedData = (BYTE *)"a";
	response.cbRequested = 1;
	assert(ctx->ServerFileContentsResponse(ctx, &response) == CHANNEL_RC_OK);
	response.streamId = request->streamId;
	response.requestedData = (BYTE *)"b";
	return ctx->ServerFileContentsResponse(ctx, &response);
}

static void verify_read_retry(void)
{
	CliprdrClientContext ctx = {0};
	FILEDESCRIPTORW desc = {0};
	IStream *stream;
	char value;
	ULONG read;
	desc.dwFlags = FD_FILESIZE;
	desc.nFileSizeLow = 1;
	ctx.ClientFileContentsRequest = delayed_read;
	ctx.ResponseWaitTimeoutSecs = 1;
	assert(init_cliprdr(&ctx));
	stream = (IStream *)CliprdrStream_New(1, 0, ctx.Custom, &desc, 17);
	assert(stream);
	assert(IStream_Read(stream, &value, 1, &read) == E_FAIL && read == 0);
	assert(IStream_Read(stream, &value, 1, &read) == S_OK && read == 1 && value == 'b');
	IStream_Release(stream);
	assert(uninit_cliprdr(&ctx));
}

static void verify_lifetime(void)
{
	CliprdrClientContext ctx = {0};
	DWORD before = 0, after = 0;
	reject_listener = TRUE;
	assert(!init_cliprdr(&ctx) && !ctx.Custom);
	reject_listener = FALSE;
	for (int i = 0; i < 24; i++)
	{
		assert(init_cliprdr(&ctx));
		assert(ctx.Custom && IsWindow(((wfClipboard *)ctx.Custom)->hwnd));
		SendMessage(((wfClipboard *)ctx.Custom)->hwnd, WM_CLOSE, 0, 0);
		assert(IsWindow(((wfClipboard *)ctx.Custom)->hwnd));
		assert(uninit_cliprdr(&ctx));
		assert(!ctx.Custom && !uninit_cliprdr(&ctx));
		if (i == 3)
			assert(GetProcessHandleCount(GetCurrentProcess(), &before));
	}
	assert(GetProcessHandleCount(GetCurrentProcess(), &after));
	printf("Handle count after startup %lu, after 20 more cycles %lu\n", before, after);
	assert(after <= before + 2);
}

int wmain(int argc, wchar_t **argv)
{
	assert(argc == 2);
	verify_files(argv[1]);
	verify_ownership();
	verify_read_retry();
	verify_lifetime();
	puts("Windows file clipboard tests passed.");
	return 0;
}
