"""Two disposable clients for the isolated Wayland drag test."""
import sys

if sys.argv[1] == "source":
    import gi
    gi.require_version("Gtk", "4.0")
    gi.require_version("Gdk", "4.0")
    from gi.repository import Gdk, GLib, Gtk

    window = Gtk.Window(title="drag-source")
    window.set_default_size(320, 300)
    label = Gtk.Label(label="Test drag")
    drag = Gtk.DragSource()
    drag.set_actions(Gdk.DragAction.COPY)
    drag.set_content(Gdk.ContentProvider.new_for_value("sample"))
    label.add_controller(drag)
    window.set_child(label)
    window.present()
    GLib.MainLoop().run()
else:
    import ctypes as c
    glfw = c.CDLL("libglfw.so.3")
    glfw.glfwCreateWindow.restype = c.c_void_p
    assert glfw.glfwInit()
    window = c.c_void_p(glfw.glfwCreateWindow(400, 300, b"glfw-target", None, None))
    assert window.value
    glfw.glfwMakeContextCurrent(window)
    glfw.glfwSwapBuffers(window)
    while not glfw.glfwWindowShouldClose(window):
        glfw.glfwWaitEventsTimeout(c.c_double(0.01))
