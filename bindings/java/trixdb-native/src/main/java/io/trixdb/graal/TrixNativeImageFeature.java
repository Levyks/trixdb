package io.trixdb.graal;

import io.trixdb.nativeffi.TrixNative;
import org.graalvm.nativeimage.Platform;
import org.graalvm.nativeimage.hosted.Feature;
import org.graalvm.nativeimage.hosted.RuntimeClassInitialization;
import org.graalvm.nativeimage.hosted.RuntimeJNIAccess;
import org.graalvm.nativeimage.hosted.RuntimeResourceAccess;

/** Registers the generated JNI bridge and the native library for the image target. */
public final class TrixNativeImageFeature implements Feature {
    @Override
    public void beforeAnalysis(BeforeAnalysisAccess access) {
        RuntimeClassInitialization.initializeAtRunTime(
                "io.trixdb.nativeffi.Native",
                "io.trixdb.nativeffi.BoltFFINativeRuntime");
        try {
            Class<?> error = Class.forName(
                    "io.trixdb.nativeffi.BoltFfiErrorBufferException", false,
                    TrixNativeImageFeature.class.getClassLoader());
            RuntimeJNIAccess.register(error);
            RuntimeJNIAccess.register(error.getDeclaredConstructor(byte[].class));
            RuntimeJNIAccess.register(RuntimeException.class, IllegalArgumentException.class);
            RuntimeJNIAccess.register(
                    RuntimeException.class.getConstructor(String.class),
                    IllegalArgumentException.class.getConstructor(String.class));
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("Cannot register the TrixDB JNI error bridge", e);
        }

        String resource = null;
        if (Platform.includedIn(Platform.WINDOWS_AMD64.class)) {
            resource = "native/windows-x86_64/trixdb_ffi_jni.dll";
        } else if (Platform.includedIn(Platform.LINUX_AMD64.class)) {
            resource = "native/linux-x86_64/libtrixdb_ffi_jni.so";
        } else if (Platform.includedIn(Platform.LINUX_AARCH64.class)) {
            resource = "native/linux-aarch64/libtrixdb_ffi_jni.so";
        }
        if (resource != null) {
            RuntimeResourceAccess.addResource(TrixNative.class.getModule(), resource);
        }
    }
}
