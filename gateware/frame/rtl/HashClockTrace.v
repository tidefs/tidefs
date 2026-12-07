(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Differential testbench. The expected bus is the actual Exchange argument;
   all next states are from the standalone scheduled rule, not an RTL model. *)
From Koika Require Import TypedSemantics TypeInference Desugaring.
Require Import FrameHash.
From Coq Require Import Strings.String Strings.Ascii Numbers.DecimalString.
Import ListNotations.
Definition regs := ContextEnv.(env_t) R.
Definition response (cmd:N) (p:port) : Sig_denote (Sigma p) := fun _ => Bits.of_N 260 cmd.
Definition check_offer := tc_action R Sigma tt [] (bits_t 259) (desugar_action tt offer_body).
Definition observed := extract_success check_offer (eq_refl true <: is_success check_offer=true).
Definition offered (s:regs) := match interp_action s (response 0) CtxEmpty log_empty log_empty observed with
 | Some (_,bits,_)=>Bits.to_N bits | None=>N.pow 2 259 end.
Definition edge (s:regs) (cmd:N) := interp_cycle (response cmd) rules schedule s.
Definition pins (ctrl:nat) (beat:N) := N.lor (N.shiftl (N.of_nat ctrl) 256) beat.
(* Use distinct low/high halves and chunk identities. Assert junk start/take
   on stalls and valid junk data while the compression unit is busy. *)
Definition pair (salt i:nat) : list N :=
 let x:=N.of_nat (salt + 2*i) in let y:=N.succ x in
 [pins 5 99; pins 7 x; pins 5 123; pins 7 (N.lor (N.shiftl y 192) x)] ++
 List.repeat (pins 7 42) 7 ++
 (if Nat.eqb i 31 || Nat.eqb i 63 then List.repeat (pins 7 42) 7 else []) ++
 (if Nat.eqb i 63 then List.repeat (pins 7 42) 7 else []).
Definition frame salt := pins 7 777 :: List.concat (List.map (pair salt) (seq 0 64)).
Definition a := frame 97.
Definition b := frame 151.
Definition killed := firstn (Nat.pred (List.length a)) a.
Definition scenario := [pins 3 0; pins 15 0; pins 7 0; pins 2 999; pins 15 0] ++
 killed ++ [pins 15 42; pins 3 99] ++ b ++ [pins 6 55; pins 1 77] ++
 a ++ [pins 6 42; pins 15 42; pins 0 0].
Definition initial_regs : regs := ContextEnv.(create) initial.
(* Pin the intended cut to the model's actual root round, and the two
   transfers to ready results. A shortened trace must not silently pass. *)
Definition after cmds := List.fold_left edge cmds initial_regs.
Example reset_cut_is_last_root_round : let s:=after killed in
 (Bits.to_nat s.[Phase],Bits.to_nat s.[Node],Bits.to_nat s.[RoundNo])=(3,2,6).
Proof. vm_compute. reflexivity. Qed.
Example full_frame_reaches_result : Bits.to_nat (after b).[Phase]=4.
Proof. vm_compute. reflexivity. Qed.
Definition dec n := NilZero.string_of_uint (N.to_uint n).
Definition newline := String (ascii_of_nat 10) EmptyString.
Fixpoint rows (s:regs) cmds : list string := match cmds with
 | [] => [("END " ++ dec (offered s))%string]
 | cmd::tail => (dec cmd ++ " " ++ dec (offered s))%string :: rows (edge s cmd) tail end.
Set Printing Width 100000.
Redirect "clock_trace" Eval vm_compute in String.concat newline (rows initial_regs scenario).
