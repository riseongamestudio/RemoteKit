#nullable enable
using System.Buffers;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows.Media;
using System.Windows.Media.Imaging;
namespace RemoteKit.IPhoneMirror;
internal static class FrameDecoder {
 internal sealed record Frame(int Width,int Height,byte[] Pixels,string Backend);
 [DefaultDllImportSearchPaths(DllImportSearchPath.ApplicationDirectory)]
 [DllImport("turbojpeg.dll",CallingConvention=CallingConvention.Cdecl)] static extern IntPtr tjInitDecompress();
 [DefaultDllImportSearchPaths(DllImportSearchPath.ApplicationDirectory)]
 [DllImport("turbojpeg.dll",CallingConvention=CallingConvention.Cdecl)] static extern int tjDestroy(IntPtr h);
 // Windows unsigned long is 32-bit on x64.
 [DefaultDllImportSearchPaths(DllImportSearchPath.ApplicationDirectory)]
 [DllImport("turbojpeg.dll",CallingConvention=CallingConvention.Cdecl)] static extern int tjDecompressHeader3(IntPtr h,byte[] src,uint count,out int w,out int height,out int sampling,out int color);
 [DefaultDllImportSearchPaths(DllImportSearchPath.ApplicationDirectory)]
 [DllImport("turbojpeg.dll",CallingConvention=CallingConvention.Cdecl)] static extern int tjDecompress2(IntPtr h,byte[] src,uint count,byte[] dst,int w,int pitch,int height,int format,int flags);
 [DefaultDllImportSearchPaths(DllImportSearchPath.ApplicationDirectory)]
 [DllImport("turbojpeg.dll",CallingConvention=CallingConvention.Cdecl)] static extern IntPtr tjGetScalingFactors(out int count);
 [StructLayout(LayoutKind.Sequential)] struct Factor { public int Num,Den; }
 internal static Frame Decode(byte[] bytes,int count,int width,bool native=true) {
  if(native && !HasColorProfile(bytes,count)) { try { var frame=Turbo(bytes,count,int.MaxValue);if(frame!=null)return frame; }
   catch(Exception e) when(e is DllNotFoundException or EntryPointNotFoundException or BadImageFormatException) { } }
  return Wic(bytes,count,width);
 }
 static bool HasColorProfile(byte[] bytes,int count) {
  // WIC retains color management for non-screen JPEGs with an embedded ICC profile.
  for(int i=2;i+4<count;) {
   if(bytes[i++]!=0xff)return false;
   while(i<count && bytes[i]==0xff)i++;
   if(i>=count)return false;int marker=bytes[i++];
   if(marker==0xda||marker==0xd9)return false;
   if(marker==0x01||(marker>=0xd0&&marker<=0xd7))continue;
   if(i+2>count)return false;int length=(bytes[i]<<8)|bytes[i+1];
   if(length<2||i+length>count)return false;
   if(marker==0xe2&&length>=14 && bytes.AsSpan(i+2,12).SequenceEqual("ICC_PROFILE\0"u8))return true;
   i+=length;
  }
  return false;
 }
 internal static Frame? Turbo(byte[] bytes,int count,int width) {
  var handle=tjInitDecompress();if(handle==IntPtr.Zero)return null;
  byte[]? pixels=null;
  try {
   if(tjDecompressHeader3(handle,bytes,(uint)count,out int sw,out int sh,out _,out int color)!=0 || sw<=0||sh<=0||sw>16384||sh>16384||color==3||color==4)return null;
   // Choose the smallest native DCT output at least as detailed as the requested viewport.
   int target=Math.Clamp(width,1,sw), n=1,d=1;
   var factors=tjGetScalingFactors(out int len);
   for(int i=0;i<len;i++) {var f=Marshal.PtrToStructure<Factor>(IntPtr.Add(factors,i*8));
    if(f.Num>0&&f.Den>0&&(sw*f.Num+f.Den-1)/f.Den>=target&&(long)f.Num*d<(long)n*f.Den){n=f.Num;d=f.Den;}}
   int w=(sw*n+d-1)/d,h=(sh*n+d-1)/d;
   if((long)w*h>40_000_000)return null;
   pixels=ArrayPool<byte>.Shared.Rent(checked(w*h*4));
   // BGRA guarantees opaque X bytes; default accurate DCT and fancy chroma upsampling retained.
   if(tjDecompress2(handle,bytes,(uint)count,pixels,w,w*4,h,8,0)!=0)return null;
   var frame=new Frame(w,h,pixels,"turbojpeg");pixels=null;return frame;
  } finally {if(pixels!=null)ArrayPool<byte>.Shared.Return(pixels);tjDestroy(handle);}
 }
 internal static Frame Wic(byte[] bytes,int count,int width) {
  using var ms=new MemoryStream(bytes,0,count,false);
  var bi=new BitmapImage();bi.BeginInit();bi.DecodePixelWidth=width;bi.CacheOption=BitmapCacheOption.OnLoad;bi.StreamSource=ms;bi.EndInit();
  BitmapSource src=bi;if(src.Format!=PixelFormats.Bgr32)src=new FormatConvertedBitmap(bi,PixelFormats.Bgr32,null,0);
  var pixels=ArrayPool<byte>.Shared.Rent(checked(src.PixelWidth*src.PixelHeight*4));
  try {src.CopyPixels(pixels,src.PixelWidth*4,0);return new Frame(src.PixelWidth,src.PixelHeight,pixels,"wic");}
  catch {ArrayPool<byte>.Shared.Return(pixels);throw;}
 }
}
