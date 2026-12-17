package io.trixdb.bench;

import io.trixdb.nativeffi.TrixNative;

/** Fresh-JVM probe for native loading and ABI verification. */
public final class NativeProbe {
    private NativeProbe() {}

    public static void main(String[] args) {
        try {
            int abi = TrixNative.abiVersion();
            System.out.println("abi=" + abi + " engine=" + TrixNative.engineVersion());
            System.exit(abi == TrixNative.EXPECTED_ABI_VERSION ? 0 : 2);
        } catch (Throwable failure) {
            System.out.println("error=" + failure.getClass().getName() + ": " + failure.getMessage());
            Throwable cause = failure.getCause();
            if (cause != null) {
                System.out.println("cause=" + cause.getClass().getName() + ": " + cause.getMessage());
            }
            System.exit(3);
        }
    }
}
