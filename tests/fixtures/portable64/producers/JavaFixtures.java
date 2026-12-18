// PORTABLE64 fixtures: Java RoaringBitmap producers and readers.
//
//   write  DIR   build DIR/datasets/*.ranges with Roaring64NavigableMap and
//                Roaring64Bitmap (ART), run-optimize, write
//                DIR/bin/<dataset>.java-navigablemap.bin and .java-art.bin
//   verify DIR   decode every DIR/bin/*.bin with both types and compare with
//                its dataset
//
// Run (single-file source launch, JDK 11+):
//   java -cp RoaringBitmap-<v>.jar producers/JavaFixtures.java write DIR

import java.io.*;
import java.nio.file.*;
import java.util.*;
import org.roaringbitmap.longlong.Roaring64Bitmap;
import org.roaringbitmap.longlong.Roaring64NavigableMap;

public class JavaFixtures {
  interface B {
    void add(long v);
    void runOptimize();
    void writePortable(DataOutput out) throws IOException;
    void readPortable(DataInput in) throws IOException;
    long cardinality();
    Iterator<Long> values();
  }

  static B navigable() {
    Roaring64NavigableMap m = new Roaring64NavigableMap();
    return new B() {
      public void add(long v) { m.addLong(v); }
      public void runOptimize() { m.runOptimize(); }
      public void writePortable(DataOutput o) throws IOException { m.serializePortable(o); }
      public void readPortable(DataInput i) throws IOException { m.deserializePortable(i); }
      public long cardinality() { return m.getLongCardinality(); }
      public Iterator<Long> values() { var it = m.getLongIterator(); return new Iterator<>() {
        public boolean hasNext() { return it.hasNext(); } public Long next() { return it.next(); } }; }
    };
  }

  static B art() {
    Roaring64Bitmap m = new Roaring64Bitmap();
    return new B() {
      public void add(long v) { m.addLong(v); }
      public void runOptimize() { m.runOptimize(); }
      public void writePortable(DataOutput o) throws IOException { m.serializePortable(o); }
      public void readPortable(DataInput i) throws IOException { m.deserializePortable(i); }
      public long cardinality() { return m.getLongCardinality(); }
      public Iterator<Long> values() { var it = m.getLongIterator(); return new Iterator<>() {
        public boolean hasNext() { return it.hasNext(); } public Long next() { return it.next(); } }; }
    };
  }

  static final Map<String, java.util.function.Supplier<B>> PRODUCERS =
      new LinkedHashMap<>(Map.of("java-navigablemap", JavaFixtures::navigable, "java-art", JavaFixtures::art));

  static List<long[]> ranges(Path p) throws IOException {
    List<long[]> out = new ArrayList<>();
    for (String line : Files.readAllLines(p)) {
      if (line.startsWith("#") || line.isBlank()) continue;
      String[] t = line.trim().split("\\s+");
      long lo = Long.parseUnsignedLong(t[0]);
      out.add(new long[] {lo, t.length > 1 ? Long.parseUnsignedLong(t[1]) : lo});
    }
    return out;
  }

  static B build(java.util.function.Supplier<B> s, List<long[]> r) {
    B b = s.get();
    // Per-value adds: avoids exclusive-end overflow at 2^63 - 1 and keeps the
    // two types on the same code path. Datasets are small.
    for (long[] x : r) for (long v = x[0]; ; v++) { b.add(v); if (v == x[1]) break; }
    return b;
  }

  static TreeMap<String, Path> datasets(Path dir) throws IOException {
    TreeMap<String, Path> m = new TreeMap<>();
    try (var s = Files.list(dir.resolve("datasets"))) {
      s.filter(p -> p.toString().endsWith(".ranges"))
          .forEach(p -> m.put(p.getFileName().toString().replace(".ranges", ""), p));
    }
    return m;
  }

  public static void main(String[] args) throws Exception {
    Path dir = Paths.get(args[1]);
    if (args[0].equals("write")) {
      Files.createDirectories(dir.resolve("bin"));
      for (var e : datasets(dir).entrySet()) {
        var r = ranges(e.getValue());
        for (var p : PRODUCERS.entrySet()) {
          B b = build(p.getValue(), r);
          b.runOptimize();
          var bytes = new ByteArrayOutputStream();
          b.writePortable(new DataOutputStream(bytes));
          Files.write(dir.resolve("bin/" + e.getKey() + "." + p.getKey() + ".bin"), bytes.toByteArray());
          System.out.println(e.getKey() + ": " + p.getKey() + " " + bytes.size() + " bytes");
        }
      }
      return;
    }
    boolean ok = true;
    var sets = datasets(dir);
    List<Path> bins = new ArrayList<>();
    try (var s = Files.list(dir.resolve("bin"))) { s.filter(p -> p.toString().endsWith(".bin")).sorted().forEach(bins::add); }
    for (Path f : bins) {
      String fname = f.getFileName().toString();
      var want = ranges(sets.get(fname.split("\\.")[0]));
      byte[] data = Files.readAllBytes(f);
      for (var p : PRODUCERS.entrySet()) {
        String err = null;
        try {
          var in = new ByteArrayInputStream(data);
          B b = p.getValue().get();
          b.readPortable(new DataInputStream(in));
          if (in.available() != 0) err = in.available() + " trailing bytes";
          else err = compare(b, want);
        } catch (Exception ex) {
          err = ex.toString();
        }
        if (err != null) { ok = false; System.out.println("FAIL " + p.getKey() + " <- " + fname + ": " + err); }
      }
    }
    System.out.println("java verify: " + (ok ? "all OK" : "FAILURES"));
    System.exit(ok ? 0 : 1);
  }

  static String compare(B b, List<long[]> want) {
    long n = 0;
    for (long[] x : want) n += x[1] - x[0] + 1;
    if (b.cardinality() != n) return b.cardinality() + " values, want " + n;
    var it = b.values();
    for (long[] x : want)
      for (long v = x[0]; ; v++) {
        long g = it.next();
        if (g != v) return "value " + Long.toUnsignedString(g) + ", want " + Long.toUnsignedString(v);
        if (v == x[1]) break;
      }
    return null;
  }
}
