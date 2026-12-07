(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Strings.String.
(* Framing and uid admission precede this cut. [same] is byte equality of the
   submitted and serving instance IDs. Distinct attachments must have distinct
   IDs; randomness, OS credentials and endpoint lifetime are trusted inputs. *)
Inductive op := Observe | Pause | Resume | Cancel.
Definition changes o := match o with Observe=>false|_=>true end.
Definition stale o same := changes o && negb same.
Definition dispatch o same (current:bool*bool) :=
  if stale o same then current else match o with
  | Observe=>current | Pause=>(true,snd current) | Resume=>(false,snd current)
  | Cancel=>(true,false) end.
Theorem other_instance_never_changes o current : dispatch o false current=current.
Proof. destruct o;reflexivity. Qed.
Theorem observation_is_inert same current : dispatch Observe same current=current.
Proof. destruct same;reflexivity. Qed.
Theorem cancel_pauses_and_drops_current_work current : dispatch Cancel true current=(true,false).
Proof. reflexivity. Qed.
(* Emit exactly the two-input truth table for the gate in serve_one. *)
Local Open Scope string_scope.
Definition rust (b:bool) := if b then "true" else "false".
Definition guard := "match (a != Action::Status, q[16..] == token[..]) { (false,false) => " ++ rust (stale Observe false) ++ ", (false,true) => " ++ rust (stale Observe true) ++ ", (true,false) => " ++ rust (stale Pause false) ++ ", (true,true) => " ++ rust (stale Pause true) ++ " }".
Set Printing Width 1000000.
Redirect "instance_guard" Eval vm_compute in guard.
