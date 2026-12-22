use gedk_ysfx_host::{BUTTON_LEFT, Effect, MOD_SHIFT};

#[test]
fn runs_a_hand_written_gain_effect() {
    let mut fx = Effect::load(
        "desc:Half gain\nslider1:0.5<0,1,0.01>Gain\n\n@sample\nspl0 = spl0 * slider1;\n",
    )
    .unwrap();
    let out = fx.process(&[vec![1.0, -0.5]], 1);
    assert!((out[0][0] - 0.5).abs() < 1e-9);
    assert!((out[0][1] + 0.25).abs() < 1e-9);
    assert_eq!(fx.name(), "Half gain");
}

#[test]
fn delivers_mouse_key_window_and_resize_events_to_gfx() {
    let mut fx = Effect::load(
        "desc:Input test\n\
         slider1:0<-1000,10000,1>X\n\
         slider2:0<-1000,10000,1>Cap\n\
         slider3:0<-1000,10000,1>Wheel\n\
         slider4:0<-1000,10000,1>Key\n\
         slider5:0<-1000,10000,1>Win\n\
         slider6:0<0,2000,1>W\n\
         @gfx 100 80\n\
         slider1 = mouse_x;\n\
         slider2 = mouse_cap;\n\
         slider3 = mouse_wheel;\n\
         mouse_wheel = 0;\n\
         slider4 = gfx_getchar();\n\
         slider5 = gfx_getchar(65536);\n\
         slider6 = gfx_w;\n",
    )
    .unwrap();

    fx.render_frame();
    fx.set_window_state(true, true, true);
    fx.update_mouse(MOD_SHIFT, 42, 17, BUTTON_LEFT, 1.0, 0.0);
    fx.add_key(0, b'a' as u32, true);
    let frame = fx.render_frame();
    assert_eq!((frame.width, frame.height), (100, 80));
    assert_eq!(fx.slider(1), 42.0);
    assert_eq!(fx.slider(2), 9.0); // left (1) + shift (8)
    assert!(fx.slider(3) > 0.0);
    assert_eq!(fx.slider(4), b'a' as f64);
    assert_eq!(fx.slider(5), 15.0); // 1 | 2 | 4 | 8
    assert_eq!(fx.slider(6), 100.0);

    fx.resize_gfx(320, 180);
    let resized = fx.render_frame();
    assert_eq!((resized.width, resized.height), (320, 180));
    assert_eq!(fx.slider(6), 320.0);
}

#[test]
fn gfx_showmenu_returns_the_host_reply() {
    let mut fx = Effect::load(
        "desc:Menu test\n\
         slider1:0<-1,10,1>Picked\n\
         @gfx 100 80\n\
         mouse_cap & 1 ? slider1 = gfx_showmenu(\"a|b|c\");\n",
    )
    .unwrap();

    fx.render_frame();
    fx.set_menu_reply(2);
    fx.update_mouse(0, 10, 10, BUTTON_LEFT, 0.0, 0.0);
    fx.render_frame();
    assert_eq!(fx.last_menu().as_deref(), Some("a|b|c"));
    assert_eq!(fx.slider(1), 2.0);

    fx.set_menu_reply(0);
    fx.update_mouse(0, 10, 10, 0, 0.0, 0.0);
    fx.update_mouse(0, 10, 10, BUTTON_LEFT, 0.0, 0.0);
    fx.render_frame();
    assert_eq!(fx.slider(1), 0.0);
}
