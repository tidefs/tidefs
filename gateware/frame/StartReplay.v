(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Observe the actual VerifyIO argument before and after the same scheduled
   tick. Do not infer admission or retirement from private verifier registers. *)
From Koika Require Import TypedSemantics.
Require Import FrameVerify VerifyReplay JoinReplay.
Import ListNotations.
Local Open Scope N_scope.
Definition response (input:N) (p:port) : Sig_denote (Sigma p) := fun _ => Bits.of_N 1726 input.
Definition start_tick (s:state) input := interp_cycle (response input) rules schedule s.
Definition offered_word (s:state) : N :=
  match interp_action s (response 0) CtxEmpty log_empty log_empty checked_offer with
  | Some (_,word,_) => Bits.to_N word
  | None => 2^455 (* invalid padding bit; not a legal offer *) end.
Fixpoint octets (n:nat) (v:N) : list N := match n with
  | O => [] | S k => N.land v 255 :: octets k (N.shiftr v 8) end.
Definition observation (s:state) input :=
  octets 57 (offered_word s) ++ octets 216 input ++ octets 57 (offered_word (start_tick s input)).
Definition join_start m t ticket binding :=
  join_input (sample 0 4 0 (manifest_word m) t) 1 ticket binding 0 0 0.
(* Independent ABI oracle, not the transport implementation. On disagreement,
   withhold start rather than constructing a passing input for the host. *)
Definition checked_start m t ticket binding address command supplied :=
  let expected := pack [(16,1);(8,2);(8,0);(32,0);(128,t);(64,address);(32,4096);
    (16,FrameReplay.kind_id m);(16,1);(128,FrameReplay.object_id m);
    (64,FrameReplay.version_id m);(64,FrameReplay.ordinal_id m);(256,FrameReplay.digest m);
    (64,ticket);(64,binding);(64,0)] in
  if N.eqb command expected && N.eqb supplied (join_start m t ticket binding)
  then supplied else 0.
Definition start_observations a :=
  [observation fresh (N.ldiff a (N.shiftl (2^64-1) 1084)); (* refused, not merely captured *)
   observation fresh (N.lxor a (2^571));         (* different dataset, same tag *)
   observation fresh a].

(* Resume the first slot with the receipt handed off by Rust. The third
   command starts after both takes. Its framing error offers a terminal word;
   reset competes with take. Only the final delayed callback is counterfactual. *)
Definition next_observation m words t ticket record pins t2 a cmd cmd3 :=
  let slot := start_tick fresh a in
  (* Check the actual queue-driven valid and record pins independently. If
     they disagree, withhold the receipt; never substitute a passing one. *)
  let rx := if N.eqb pins (join_input 0 0 0 0 1 record 0) then pins else 0 in
  (* A simultaneous abort for a different operation in this session must
     neither cancel this slot nor prevent consumption of its receipt. *)
  let first := N.setbit (N.lor (sample (hd 0 words) 6 32 77 (N.lxor t (2^64))) rx) 1725 in
  match words with [] => [] | _::ws =>
  match drive_with send_beat 77 800 (start_tick slot first) ws with
  | None => []
  | Some result =>
    let stable := joined_output t ticket 0 (FrameReplay.digest m) 1 in
    let take := if N.eqb (offered_word result) stable then noise 0 1 32 else 0 in
    let held := start_tick result 0 in
    let taken := start_tick held take in
    let second := start_tick taken cmd in
    let aborted := start_tick second (abort_input t2) in
    let take2 := noise 0 1 32 in
    let drained := start_tick aborted take2 in
    let third := start_tick drained cmd3 in
    let short := start_tick third (noise 0 18 32) in
    [observation slot cmd;                    (* busy: not another start *)
     observation slot first;                  (* actual sampled receipt pins *)
     observation result 0;                    (* result held, not consumed *)
     observation held take;                   (* resume without reset *)
     observation taken cmd;
     observation aborted take2;
     observation drained cmd3;
     observation short (N.setbit take2 259);
     observation short take2] end end.

(* Fixed-width hex avoids depending on Coq's decimal or list pretty printer.
   No expected admission decision is sent to the host. *)
From Coq Require Import Strings.String Strings.Ascii.
Definition digit n := ascii_of_nat (if Nat.ltb n 10 then 48+n else 87+n).
Fixpoint hex_row (xs:list N) : string := match xs with
 | [] => EmptyString | x::rest => String (digit (N.to_nat (N.shiftr x 4)))
   (String (digit (N.to_nat (N.land x 15))) (hex_row rest)) end.
Fixpoint hex_rows (xs:list (list N)) : string := match xs with
 | [] => EmptyString | x::rest => String.append (hex_row x) (String (ascii_of_nat 10) (hex_rows rest)) end.
