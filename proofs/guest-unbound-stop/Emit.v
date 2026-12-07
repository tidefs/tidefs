(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Strings.String.
From TideGuest Require Import BeforeBind.
Import ListNotations.
Open Scope string_scope.
Definition bit := [false;true].
Definition cases := List.flat_map (fun o => List.flat_map (fun v => List.map (fun b:bool =>
  match snd(stop (S o (if b then Some 65534%N else None) 2 (Some 2048%N)) v) with
  | [ReleaseQueue;ReplyBase n] => if N.eqb n 65534 then "R" else "!"
  | [] => "-" | _=>"!" end) bit) bit) bit.
Redirect "cases" Eval vm_compute in (String.concat "" cases).
