(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Observe the actual VerifyIO argument before and after the same scheduled
   tick. Never infer admission from the simulator's phase or command register. *)
From Koika Require Import TypedSemantics.
Require Import FrameVerify VerifyReplay JoinReplay.
Import ListNotations.
Local Open Scope N_scope.
Definition response (input:N) (p:port) : Sig_denote (Sigma p) := fun _ => Bits.of_N 1726 input.
Definition start_tick (s:state) input := interp_cycle (response input) rules schedule s.
Definition controls (s:state) : N :=
  match interp_action s (response 0) CtxEmpty log_empty log_empty checked_offer with
  | Some (_,word,_) => Bits.to_N (Bits.slice 387 4 word)
  | None => 16 (* outside the four-bit field; the reader must reject it *) end.
Fixpoint octets (n:nat) (v:N) : list N := match n with
  | O => [] | S k => N.land v 255 :: octets k (N.shiftr v 8) end.
Definition observation (s:state) input :=
  controls s :: octets 216 input ++ [controls (start_tick s input)].
Definition join_start m t ticket binding :=
  join_input (sample 0 4 0 (manifest_word m) t) 1 ticket binding 0 0 0.
Definition start_observations m t ticket binding t2 ticket2 binding2 :=
  let a := join_start m t ticket binding in
  let b := join_start m t2 ticket2 binding2 in
  let active := start_tick fresh a in
  [observation fresh (join_start m t 0 binding); (* refused, not merely captured *)
   observation fresh (N.setbit a 259);           (* simultaneous reset *)
   observation fresh (N.lxor a (2^571));         (* different dataset, same tag *)
   observation fresh a;
   observation active b].                        (* busy: ready for a beat, not a start *)

(* Resume the first admitted slot with the bytes handed off by Rust. Never
   force a reset to make the slot look available. If the terminal offer is
   wrong we withhold take; the host cannot see a successful second start. *)
Definition next_observation m words t ticket binding record t2 ticket2 binding2 :=
  let slot := start_tick fresh (join_start m t ticket binding) in
  match joined_stream slot record words with
  | None => []
  | Some result =>
    let stable := joined_output t ticket 0 (FrameReplay.digest m) 1 in
    let taken := clock_else result stable (noise 0 1 32) 0 in
    [observation taken (join_start m t2 ticket2 binding2)] end.

(* Fixed-width hex avoids depending on Coq's decimal or list pretty printer.
   No expected admission decision is sent to the host. *)
From Coq Require Import Strings.String Strings.Ascii.
Definition digit n := ascii_of_nat (if Nat.ltb n 10 then 48+n else 87+n).
Fixpoint hex_row (xs:list N) : string := match xs with
 | [] => EmptyString | x::rest => String (digit (N.to_nat (N.shiftr x 4)))
   (String (digit (N.to_nat (N.land x 15))) (hex_row rest)) end.
Fixpoint hex_rows (xs:list (list N)) : string := match xs with
 | [] => EmptyString | x::rest => String.append (hex_row x) (String (ascii_of_nat 10) (hex_rows rest)) end.
