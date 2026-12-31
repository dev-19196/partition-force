using System.Runtime.InteropServices;

namespace PartitionForge.Native;

/// <summary>P/Invoke tới pforge_core.dll (Rust). Chuỗi UTF-8, chuỗi trả về phải free bằng pf_free_string.</summary>
internal static class CoreNative
{
    private const string Lib = "pforge_core";

    /// <returns>Khác 0 để tiếp tục, 0 để dừng an toàn (resume được).</returns>
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    public delegate int ProgressCallback(ulong done, ulong total, IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_version();

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_last_error();

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern void pf_free_string(IntPtr s);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_read_layout([MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_validate_move(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        uint slot,
        ulong newOffset);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_move_partition(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        uint slot,
        ulong newOffset,
        ulong chunkBytes,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string journalPath,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_copy_partition(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string srcPath,
        ulong srcOffset,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string dstPath,
        ulong dstOffset,
        int keepGuid,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_clone_disk(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string srcPath,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string dstPath,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string mapsJson,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string newDiskId,
        int keepPartIds,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_convert_disk(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string to,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string newDiskId);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_set_logical([MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath, ulong offset, int toLogical);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_scan(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        ulong offset,
        ulong length,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_wipe(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        ulong offset,
        ulong length,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string mode,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_fat_limits([MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath, ulong offset);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_fat_resize(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string devicePath,
        ulong offset,
        ulong newLength,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string journalPath,
        ProgressCallback? callback,
        IntPtr ctx);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr pf_read_journal([MarshalAs(UnmanagedType.LPUTF8Str)] string journalPath);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int pf_resume(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string journalPath,
        ProgressCallback? callback,
        IntPtr ctx);
}
