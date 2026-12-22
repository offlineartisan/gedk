# A BEAM peer reads the desk's retained live scene, then cues the next one.
[socket] = System.argv()

{:ok, port} =
  :gen_tcp.connect(
    {:local, String.to_charlist(socket)},
    0,
    [:binary, active: false, packet: 4],
    2_000
  )

name = "remote@beam"
field = fn value -> <<byte_size(value)::16, value::binary>> end

:ok = :gen_tcp.send(port, [0x20, field.(name), 1])
{:ok, <<0xA0, _::binary>>} = :gen_tcp.recv(port, 0, 2_000)
:ok = :gen_tcp.send(port, [0x21, field.(name), field.("scene/live")])

{:ok, <<0xA1, 20::16, "scene-desk@workbench", 10::16, "scene/live", 1, 6::32, "Encore">>} =
  :gen_tcp.recv(port, 0, 2_000)

:ok =
  :gen_tcp.send(port, [0x23, field.(name), field.("scene/selected"), 1, <<10::32, "Soundcheck">>])

:gen_tcp.close(port)
IO.puts("BEAM received Encore and cued Soundcheck")
