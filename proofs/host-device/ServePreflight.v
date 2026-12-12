(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.
(* The diagnostic may request its direct-file dispatcher. Serve accepts a
   backing pathname, not a transport option. Argument text in that scope
   must never be treated as a request to bypass the image backend. *)
Inductive command := ServeImage | QueueDiagnostic.
Definition direct_file_request (cmd:command) (flag_seen:bool) :=
  match cmd with ServeImage => false | QueueDiagnostic => flag_seen end.
Definition request_from_args {arg:Type} cmd (is_flag:arg->bool) (argv:list arg) :=
  direct_file_request cmd (existsb is_flag argv).
Theorem serve_independent_of_args {arg:Type} flag (argv:list arg) :
  request_from_args ServeImage flag argv = false.
Proof. reflexivity. Qed.
Theorem diagnostic_requests_only_flag {arg:Type} flag (argv:list arg) :
  request_from_args QueueDiagnostic flag argv = true <->
  exists a, In a argv /\ flag a = true.
Proof. apply existsb_exists. Qed.

(* Pure construction of Linux parameters returns either its refusal or a grant.
   No assumption that a constructed parameter record will be accepted by Linux. *)
Inductive backing := Create | Reopen | ClaimDevice.
Inductive step := Validate | OpenBacking.
Definition program := [Validate;OpenBacking].
Section Execution.
 Context {error:Type}.
 Inductive result := Checked | Rejected (why:error).
 Record trace := Trace { refusal:option error; attempted:list backing }.
 Fixpoint run (op:backing) (check:result) (steps:list step) := match steps with
 | [] => Trace None []
 | Validate::tl => match check with Rejected why=>Trace (Some why) [] | Checked=>run op check tl end
 | OpenBacking::tl => let rest:=run op check tl in Trace (refusal rest) (op::attempted rest)
 end.
 Theorem reject_no_effect op e : run op (Rejected e) program=Trace (Some e) [].
 Proof. reflexivity. Qed.
 Theorem open_exactly_on_grant op check : attempted (run op check program)=[op] <-> check=Checked.
 Proof. destruct check;cbn;intuition congruence. Qed.
End Execution.

(* Each valued option has a distinct slot. Its operand is opaque: occurrences
   count option names at the parser cursor, not matching text in operands. *)
Module ValueSlot.
 Inductive action := Duplicate | Missing | Store.
 Definition choose (occupied supplied:bool) :=
   if occupied then Duplicate else if supplied then Store else Missing.
 Definition present {A:Type} (v:option A) := match v with Some _=>true|None=>false end.
 Section Offers.
  Context {value:Type}.
  Fixpoint accept (held:option value) (offers:list (option value)) : option (option value) :=
   match offers with
   | [] => Some held
   | offer::rest => match choose (present held) (present offer) with
                    | Store=>accept offer rest | _=>None end
   end.
  Theorem accepting_exact held offers final : accept held offers=Some final <->
   (offers=[] /\ final=held) \/ (held=None /\ exists v, offers=[Some v] /\ final=Some v).
  Proof.
    destruct offers as [|[v|] [|x xs]], held as [h|]; cbn; split; intro H; try discriminate.
    all: try solve [left; split; congruence | right; split; [reflexivity|exists v; split; congruence]].
    all: destruct H as [[A B]|[C [w [D E]]]]; congruence. Qed.
 End Offers.
End ValueSlot.


(* The deadline is part of startup admission, not a value first interpreted
   during shutdown. The implementation uses seconds 1 through 300. *)
Definition drain_deadline_valid (seconds : nat) :=
  Nat.leb 1 seconds && Nat.leb seconds 300.

Definition deadline_preflight (seconds : nat) :=
  if drain_deadline_valid seconds then Checked else Rejected seconds.

Theorem invalid_deadline_does_not_open_backing op seconds :
  drain_deadline_valid seconds = false ->
  attempted (run op (deadline_preflight seconds) program) = [].
Proof. unfold deadline_preflight. now intros ->. Qed.

Theorem admitted_deadline_is_bounded seconds :
  drain_deadline_valid seconds = true -> 1 <= seconds /\ seconds <= 300.
Proof.
  unfold drain_deadline_valid. rewrite Bool.andb_true_iff, !PeanoNat.Nat.leb_le.
  tauto.
Qed.

Print Assumptions invalid_deadline_does_not_open_backing.
Print Assumptions admitted_deadline_is_bounded.
