package calebxzau.rdi.mc.zstd;

public enum RdiEndDirective {
    CONTINUE, FLUSH, END;

    final Object delegate;

    RdiEndDirective() {
        Class<?> type = RdiZstd.type("EndDirective");
        delegate = RdiZstd.constant(type, name(), type);
    }
}
