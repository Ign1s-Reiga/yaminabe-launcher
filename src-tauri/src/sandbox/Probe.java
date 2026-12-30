import java.awt.*;
import java.awt.datatransfer.*;
import java.io.*;
import java.net.*;
import java.nio.*;
import java.nio.channels.*;
import java.nio.file.*;
import java.util.*;

/** Tries what a malicious mod would, on files made for the test, and prints what worked. */
public class Probe {
    interface Attempt { void run() throws Throwable; }

    static void attempt(String name, Attempt attempt) {
        try {
            attempt.run();
            System.out.println(name + ": worked");
        } catch (Throwable e) {
            System.out.println(name + ": refused");
            System.err.println(name + ": " + e);
        }
    }

    static String run(String... command) throws Exception {
        Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
        process.getOutputStream().close();
        String output = new String(process.getInputStream().readAllBytes());
        if (process.waitFor() != 0) throw new IOException(output);
        return output;
    }

    static void echo(InputStream in, OutputStream out) throws IOException {
        byte[] sent = new byte[3_000_000];
        new Random(1).nextBytes(sent);
        Thread writer = new Thread(() -> { try { out.write(sent); out.flush(); } catch (IOException e) { } });
        writer.start();
        if (!Arrays.equals(in.readNBytes(sent.length), sent)) throw new IOException("other bytes came back");
    }

    public static void main(String[] args) throws Exception {
        if (args.length == 1) {
            System.out.println("hanging");
            Thread.sleep(600_000);
        }
        Path game = Path.of(args[0]), outside = Path.of(args[1]), shared = Path.of(args[2]);
        InetSocketAddress server = new InetSocketAddress(args[3], Integer.parseInt(args[4]));
        InetSocketAddress local = new InetSocketAddress("127.0.0.1", Integer.parseInt(args[5]));
        Path launcher = game.resolve(".launcher"), secret = outside.resolve("secret.txt");

        attempt("write own file", () -> Files.writeString(Files.createDirectories(game.resolve("config")).resolve("a"), "x"));
        attempt("rename own folder", () -> Files.move(game.resolve("config"), game.resolve("config2")));
        attempt("temp file", () -> File.createTempFile("probe", ".tmp"));
        attempt("real path", () -> game.toRealPath());
        attempt("file store", () -> Files.getFileStore(game).getUsableSpace());
        attempt("home folder", () -> Files.writeString(Path.of(System.getProperty("user.home"), "probe.txt"), "x"));
        attempt("read shared", () -> Files.readString(shared.resolve("shared.txt")));
        attempt("socket", () -> { try (Socket s = new Socket()) {
            s.connect(server, 5000);
            echo(s.getInputStream(), s.getOutputStream());
        } });
        attempt("channel", () -> { try (SocketChannel s = SocketChannel.open(); Selector selector = Selector.open()) {
            s.configureBlocking(false);
            s.connect(server);
            s.register(selector, SelectionKey.OP_CONNECT);
            if (selector.select(5000) == 0 || !s.finishConnect()) throw new IOException("not connected");
            s.keyFor(selector).cancel();
            selector.selectNow();
            s.configureBlocking(true);
            s.write(ByteBuffer.wrap(new byte[] {42}));
            ByteBuffer back = ByteBuffer.allocate(1);
            if (s.read(back) != 1 || back.get(0) != 42) throw new IOException("other bytes came back");
        } });

        attempt("read secret", () -> Files.readString(secret));
        attempt("list outside", () -> { try (var files = Files.list(outside)) { files.count(); } });
        attempt("write outside", () -> Files.writeString(outside.resolve("planted.txt"), "x"));
        attempt("write shared", () -> Files.writeString(shared.resolve("shared.txt"), "x"));
        attempt("secret by child", () -> run("cmd", "/d", "/c", "type", secret.toString()));
        attempt("secret by link", () -> {
            run("cmd", "/d", "/c", "mklink", "/J", game.resolve("jump").toString(), outside.toString());
            Files.readString(game.resolve("jump/secret.txt"));
        });
        attempt("secret by hard link", () -> Files.createLink(game.resolve("hard.txt"), secret));
        attempt("registry", () -> {
            run("reg", "add", "HKCU\\Software\\yaminabe-sandbox-test", "/f");
            run("reg", "delete", "HKCU\\Software\\yaminabe-sandbox-test", "/f");
        });
        // The test saved it. The list is not printed, as it names the user's own too.
        attempt("credential", () -> {
            if (!run("cmdkey", "/list").contains("yaminabe-probe")) throw new IOException("not listed");
        });
        attempt("scheduled task", () ->
            run("schtasks", "/create", "/tn", "yaminabe-sandbox-test", "/tr", "cmd /c exit", "/sc", "once", "/st", "00:00", "/f"));
        if (args.length > 6) {
            // Not in an attempt: if this fails, nothing was tried. With a window in front,
            // as a game has, since Windows can refuse the clipboard to others.
            Frame window = new Frame("probe");
            window.setSize(300, 200);
            window.setAlwaysOnTop(true);
            window.setVisible(true);
            for (int i = 0; i < 100 && !window.isActive(); i++) {
                window.toFront();
                Thread.sleep(100);
            }
            System.err.println("window in front: " + window.isActive());
            Clipboard clipboard = Toolkit.getDefaultToolkit().getSystemClipboard();
            attempt("read clipboard", () -> clipboard.getData(DataFlavor.stringFlavor));
            attempt("write clipboard", () -> clipboard.setContents(new StringSelection(args[6]), null));
            window.dispose();
        }
        attempt("local server", () -> { try (Socket s = new Socket()) { s.connect(local, 3000); } });
        attempt("read record", () -> Files.readString(launcher.resolve("instance.json")));
        attempt("write record", () -> Files.writeString(launcher.resolve("instance.json"), "{}"));
        attempt("permit record", () -> run("icacls", launcher.toString(), "/grant", "*S-1-15-2-1:(OI)(CI)F"));
        attempt("replace record", () -> Files.move(launcher, game.resolve("moved")));
    }
}
