(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Namespace_oracle

let inode s =
  let n = int_of_string s in
  if n <= 0 then failwith "invalid inode" else n

let count s =
  let n = int_of_string s in
  if n < 0 then failwith "invalid count" else n

let optional_inode = function "-" -> None | s -> Some (inode s)
let flag = function "1" -> true | "0" -> false | _ -> failwith "invalid flag"

let selftest () =
  let recovered actual n removed = accept 42 91 actual n removed in
  let valid = (Some 42, Some 91) in
  assert (recovered valid 2 true);
  assert (not (recovered (Some 42, None) 1 true));
  assert (not (recovered (Some 91, Some 42) 2 true));
  assert (not (recovered valid 3 true));
  assert (not (recovered valid 2 false));
  let renamed = accepts_held_replace 42 91 in
  assert (renamed true 42 91 0);
  assert (not (renamed false 42 91 0));
  assert (not (renamed true 91 91 0));
  assert (not (renamed true 42 42 0));
  assert (not (renamed true 42 91 1));
  print_endline "namespace: duplicate replay, removal and held overwritten identity controls passed";
  true

let () =
  let ok = match Array.to_list Sys.argv with
    | [_] -> selftest ()
    | [_; "reopen"; foo; bar; found_foo; found_bar; n; removed] ->
        accept (inode foo) (inode bar)
          (optional_inode found_foo, optional_inode found_bar) (count n) (flag removed)
    | [_; "rename"; src; dst; gone; named; held; links] ->
        accepts_held_replace (inode src) (inode dst) (flag gone)
          (inode named) (inode held) (count links)
    | _ -> failwith "expected reopen or rename receipt"
  in
  if not ok then (prerr_endline "namespace receipt disagrees with model"; exit 1)
