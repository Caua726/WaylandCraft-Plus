package dev.evvie.waylandcraft.bridge;

/**
 * An X11 (Xwayland) window. Extends WLCToplevel so it flows through the same
 * rendering, in-world display and input pipeline as native xdg toplevels.
 * It is populated from the X11-specific JNI (x11Surface/x11Title/x11Geometry)
 * and is managed by the built-in xwm, so it must NOT use the xdg-shell JNI
 * (freeToplevel/toplevelResize/maximize/...).
 */
public class WLCX11Window extends WLCToplevel {

	public WLCX11Window(long handle) {
		super(handle);
	}

}
