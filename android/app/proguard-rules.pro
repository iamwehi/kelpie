# JNA (used by the UniFFI-generated bindings) looks classes up reflectively.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**
# UniFFI-generated bindings.
-keep class io.github.iamwehi.kelpie.core.** { *; }
