(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* A transport failure may conceal a committed rename. No subsequent
   namespace operation may start while the exact pending request is unresolved. *)
Inductive state := Idle | Pending | Closed.
Definition may_observe s := match s with Idle => true | _ => false end.
Definition may_start s := may_observe s.
Definition resolve s exact quorum :=
  match s with Pending => if exact && quorum then Idle else Pending | other => other end.
Definition may_return s unmounted := match s with Idle => unmounted | _ => false end.
Theorem pending_blocks_observation_and_return unmounted :
  may_observe Pending = false /\ may_start Pending = false /\ may_return Pending unmounted = false.
Proof. repeat split. Qed.
Theorem pending_resolves_only_after_exact_quorum exact quorum :
  resolve Pending exact quorum = Idle -> exact = true /\ quorum = true.
Proof. simpl. destruct (exact && quorum) eqn:E; [now apply andb_true_iff in E|discriminate]. Qed.

(* The adapter captures the previously verified ordered rows at open. The
   existing DirectoryPage theorems apply only after fresh admission. *)
Definition directory_rows {A} s majority (captured : list A) :=
  if may_observe s && majority then Some captured else None.
Theorem directory_reply_is_captured {A} s majority (capture reply : list A) :
  directory_rows s majority capture = Some reply ->
  s = Idle /\ majority = true /\ reply = capture.
Proof. destruct s, majority; simpl; try discriminate. intros [= <-]. auto. Qed.
Theorem minority_never_serves_directory {A} s (capture : list A) :
  directory_rows s false capture = None.
Proof. now destruct s. Qed.
