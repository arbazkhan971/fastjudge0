import java.io.*;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.security.Permission;
import java.util.Locale;
import java.util.TimeZone;

/**
 * Multi-case Java runner executed inside a single isolate --cg sandbox.
 * Each test case gets a fresh URLClassLoader (platform parent only, isolating
 * static fields and bootstrap classes without exposing BatchRunner itself) and
 * a SecurityManager that traps System.exit(). On timeout, OOM, or StackOverflow,
 * the runner writes status=FALLBACK and halts so Rust re-runs remaining cases
 * individually in clean isolate containers.
 */
public final class BatchRunner {
    private static int maxCaptureBytes = 4_194_304; // 4 MB default, configurable via arg[5]
    private static volatile boolean allowHalt = false;

    private static final class ExitTrappedException extends SecurityException {
        final int code;
        ExitTrappedException(int code) {
            super("System.exit(" + code + ") trapped");
            this.code = code;
        }
    }

    private static final class CappedOutputStream extends OutputStream {
        private final ByteArrayOutputStream buf = new ByteArrayOutputStream(4096);
        private boolean truncated = false;

        @Override
        public synchronized void write(int b) {
            if (buf.size() < maxCaptureBytes) {
                buf.write(b);
            } else {
                truncated = true;
            }
        }

        @Override
        public synchronized void write(byte[] b, int off, int len) {
            int rem = maxCaptureBytes - buf.size();
            if (rem > 0) {
                int n = Math.min(rem, len);
                buf.write(b, off, n);
            }
            if (len > rem) {
                truncated = true;
            }
        }

        boolean isTruncated() {
            return truncated;
        }

        byte[] toByteArray() {
            return buf.toByteArray();
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 5) {
            System.err.println("Usage: BatchRunner <box_dir> <in_dir> <out_dir> <num_cases> <per_case_wall_ms>");
            Runtime.getRuntime().halt(2);
        }

        File boxDir = new File(args[0]);
        File inDir = new File(args[1]);
        File outDir = new File(args[2]);
        int numCases = Integer.parseInt(args[3]);
        long wallMs = Long.parseLong(args[4]);
        if (args.length >= 6) {
            maxCaptureBytes = Math.max(4096, Integer.parseInt(args[5]));
        }

        final PrintStream origOut = System.out;
        final PrintStream origErr = System.err;
        final InputStream origIn = System.in;
        final Locale origLocale = Locale.getDefault();
        final TimeZone origTz = TimeZone.getDefault();

        System.setSecurityManager(new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {
                // Kernel/isolate enforces sandboxing; Java only traps System.exit.
            }

            @Override
            public void checkPermission(Permission perm, Object context) {
            }

            @Override
            public void checkExit(int status) {
                if (!allowHalt) {
                    throw new ExitTrappedException(status);
                }
            }
        });

        URL boxUrl = boxDir.toURI().toURL();
        ClassLoader platformCl = ClassLoader.getPlatformClassLoader();

        for (int i = 0; i < numCases; i++) {
            File inFile = new File(inDir, "in_" + i + ".txt");
            File outFile = new File(outDir, "out_" + i + ".bin");
            File errFile = new File(outDir, "err_" + i + ".bin");
            File metaFile = new File(outDir, "meta_" + i + ".txt");

            CappedOutputStream outCap = new CappedOutputStream();
            CappedOutputStream errCap = new CappedOutputStream();
            PrintStream outPs = new PrintStream(outCap, true, StandardCharsets.UTF_8);
            PrintStream errPs = new PrintStream(errCap, true, StandardCharsets.UTF_8);

            final String[] statusHolder = new String[] { "OK" };
            final int[] exitHolder = new int[] { 0 };
            final boolean[] fatalVm = new boolean[] { false };
            final boolean[] timedOut = new boolean[] { false };
            final boolean[] leakedThread = new boolean[] { false };
            final long[] elapsedNs = new long[] { 0 };
            int threadsBefore = Thread.activeCount();

            try (FileInputStream fis = new FileInputStream(inFile);
                 URLClassLoader cl = new URLClassLoader(new URL[] { boxUrl }, platformCl)) {

                System.setIn(fis);
                System.setOut(outPs);
                System.setErr(errPs);

                final Class<?> mainCls = cl.loadClass("Main");
                final Method mainMethod = mainCls.getMethod("main", String[].class);
                mainMethod.setAccessible(true);

                Thread runner = new Thread(() -> {
                    long t0 = System.nanoTime();
                    try {
                        mainMethod.invoke(null, (Object) new String[0]);
                    } catch (InvocationTargetException ite) {
                        Throwable cause = ite.getCause();
                        if (cause instanceof ExitTrappedException) {
                            exitHolder[0] = ((ExitTrappedException) cause).code;
                            if (exitHolder[0] != 0) {
                                statusHolder[0] = "NZEC";
                            }
                        } else if (cause instanceof OutOfMemoryError || cause instanceof StackOverflowError) {
                            fatalVm[0] = true;
                            statusHolder[0] = "FALLBACK";
                        } else if (cause != null) {
                            statusHolder[0] = "NZEC";
                            exitHolder[0] = 1;
                            cause.printStackTrace(errPs);
                        }
                    } catch (Throwable t) {
                        if (t instanceof OutOfMemoryError || t instanceof StackOverflowError) {
                            fatalVm[0] = true;
                            statusHolder[0] = "FALLBACK";
                        } else {
                            statusHolder[0] = "NZEC";
                            exitHolder[0] = 1;
                            t.printStackTrace(errPs);
                        }
                    } finally {
                        elapsedNs[0] = System.nanoTime() - t0;
                    }
                }, "fj0-case-" + i);

                runner.start();
                runner.join(wallMs);

                if (runner.isAlive()) {
                    timedOut[0] = true;
                }
                if (Thread.activeCount() > threadsBefore) {
                    leakedThread[0] = true;
                }
            } catch (Throwable t) {
                statusHolder[0] = "NZEC";
                exitHolder[0] = 1;
                t.printStackTrace(errPs);
            } finally {
                Locale.setDefault(origLocale);
                TimeZone.setDefault(origTz);
                System.setIn(origIn);
                System.setOut(origOut);
                System.setErr(origErr);
                outPs.flush();
                errPs.flush();
            }

            if (timedOut[0] || leakedThread[0]) {
                // Thread stuck or leaked background worker threads; bail out cleanly
                // so Rust falls back to strict per-case isolate enforcement.
                writeBytes(outFile, outCap.toByteArray());
                writeBytes(errFile, errCap.toByteArray());
                writeMeta(metaFile, "FALLBACK", 0, wallMs);
                allowHalt = true;
                Runtime.getRuntime().halt(0);
                return;
            }

            if (outCap.isTruncated() || errCap.isTruncated() || fatalVm[0]) {
                writeBytes(outFile, outCap.toByteArray());
                writeBytes(errFile, errCap.toByteArray());
                writeMeta(metaFile, "FALLBACK", 1, elapsedNs[0] / 1_000_000L);
                allowHalt = true;
                Runtime.getRuntime().halt(0);
                return;
            }

            writeBytes(outFile, outCap.toByteArray());
            writeBytes(errFile, errCap.toByteArray());
            long ms = Math.max(1L, elapsedNs[0] / 1_000_000L);
            writeMeta(metaFile, statusHolder[0], exitHolder[0], ms);
        }
    }

    private static void writeBytes(File f, byte[] data) throws IOException {
        try (FileOutputStream fos = new FileOutputStream(f)) {
            fos.write(data);
        }
    }

    private static void writeMeta(File f, String status, int exit, long ms) throws IOException {
        String content = "status=" + status + "\nexit=" + exit + "\nms=" + ms + "\n";
        writeBytes(f, content.getBytes(StandardCharsets.UTF_8));
    }
}
