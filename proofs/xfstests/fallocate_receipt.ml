(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
let bad msg = failwith ("invalid fallocate receipt: " ^ msg)
let errno_name s = String.length s > 1 && s.[0] = 'E' &&
  String.for_all (function 'A'..'Z' | '0'..'9' -> true | _ -> false) s
let observed_call trace path modes off len =
  (* One strace -qq -y -e trace=fallocate per xfs_io. Do not infer the
     syscall from xfs_io's arguments, its process exit status, or the data. *)
  let f = open_in_bin trace in
  let line = Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let n = in_channel_length f in
    if n = 0 || n > 8192 then bad "missing or oversized syscall record";
    let s = really_input_string f n in
    if String.index_opt s '\n' <> Some (n-1) then bad "expected one complete syscall record";
    String.sub s 0 (n-1)) in
  let rest prefix s =
    if not (String.starts_with ~prefix s) then bad "unexpected syscall record";
    String.sub s (String.length prefix) (String.length s - String.length prefix) in
  let args = rest "fallocate(" line in
  let p = match String.index_opt args '<' with Some p -> p | None -> bad "missing fd path" in
  let fd = String.sub args 0 p in
  (match int_of_string_opt fd with
   | Some n when n >= 0 && string_of_int n = fd -> () | _ -> bad "invalid descriptor");
  let fields = rest (Printf.sprintf "<%s>, " path) (String.sub args p (String.length args - p)) in
  let comma = match String.index_opt fields ',' with Some n -> n | None -> bad "missing mode" in
  let flags = String.sub fields 0 comma |> String.split_on_char '|' |> List.sort String.compare in
  if flags <> List.sort String.compare modes then bad "unexpected mode";
  let tail = rest (Printf.sprintf ", %d, %d)" off len) (String.sub fields comma (String.length fields - comma))
    |> String.trim |> rest "= " in
  if tail = "0" then "ok" else
    let err = rest "-1 " tail in
    match String.index_opt err ' ' with
    | Some n when errno_name (String.sub err 0 n) && n+3 < String.length err &&
        err.[n+1] = '(' && String.ends_with ~suffix:")" err -> String.sub err 0 n
    | _ -> bad "unexpected fallocate return"
