(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* The authority barrier precedes a single observation of grant, cursor,
   selected namespace and bytes. A verified miss is not a transport refusal. *)
Inductive observation := Missing | Found (inode size : nat).
Definition observe majority writer root expected verified (value : observation) :=
  if majority && writer && (root =? expected) && verified then Some value else None.
Definition publish open exact (value : option observation) :=
  if open && exact then value else None.

Theorem filesystem_observation_requires_majority_and_exact_selected_root majority writer root expected verified value output :
  observe majority writer root expected verified value = Some output ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\ output = value.
Proof.
  unfold observe. destruct (majority && writer && (root =? expected) && verified) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  apply Nat.eqb_eq in C. intros H. inversion H. auto.
Qed.

Theorem filesystem_recall_or_wrong_reply_prevents_publication open exact value output :
  publish open exact value = Some output -> open = true /\ exact = true /\ value = Some output.
Proof.
  unfold publish. destruct (open && exact) eqn:E; [|discriminate].
  apply andb_true_iff in E. tauto.
Qed.

(* Share storage only after a fresh, successful observation. *)
Section DirectoryCapture.
Context {Rows : Type} (eq_rows : forall a b : Rows, {a = b} + {a <> b}).

Definition capture (fresh : option Rows) (previous : Rows) :=
  match fresh with
  | Some rows => Some (if eq_rows previous rows then previous else rows)
  | None => None
  end.

Theorem shared_directory_preserves_fresh_rows fresh previous :
  capture fresh previous = fresh.
Proof. destruct fresh as [rows|]; cbn; [destruct (eq_rows previous rows); congruence|reflexivity]. Qed.

Definition directory_page (quorum : bool) (captured : Rows) :=
  if quorum then Some captured else None.

Theorem shared_directory_cannot_serve_without_quorum captured :
  directory_page false captured = None.
Proof. reflexivity. Qed.
End DirectoryCapture.

Print Assumptions shared_directory_preserves_fresh_rows.
Print Assumptions shared_directory_cannot_serve_without_quorum.

(* Both names come from a single verified directory observation. Captured
   snapshots and separately selected observations are not inputs here. *)
Section RenamePreflight.
Variable lookup : nat -> nat -> option nat. (* selected root, name *)
Inductive rename_plan := NoSource | Alias | Occupied | Move.
Definition classify source target :=
  match source, target with
  | None, _ => NoSource
  | Some a, Some b => if a =? b then Alias else Occupied
  | Some _, None => Move
  end.
Definition rename_preflight majority writer root expected verified from to :=
  if majority && writer && (root =? expected) && verified
  then Some (classify (lookup root from) (lookup root to)) else None.
Theorem rename_preflight_uses_one_selected_view majority writer root expected verified from to plan :
  rename_preflight majority writer root expected verified from to = Some plan ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\
  plan = classify (lookup expected from) (lookup expected to).
Proof.
  unfold rename_preflight.
  destruct (majority && writer && (root =? expected) && verified) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  apply Nat.eqb_eq in C. subst root. intros [= <-]. now repeat split.
Qed.
Theorem rename_preflight_move_never_replaces source target :
  classify source target = Move -> exists inode, source = Some inode /\ target = None.
Proof.
  destruct source as [a|], target as [b|]; simpl; try discriminate.
  - now destruct (a =? b).
  - intro H. now exists a.
Qed.
End RenamePreflight.

(* The connection carries only authenticated framing. The server spends an
   increasing request number from a fixed budget before asking for a fresh
   observation. A missing/truncated/uncertain reply cannot re-enter the pool. *)
Definition observation_frame previous round used limit :=
  (previous <? round) && (used <? limit).
Definition keep_observation_stream complete exact open := complete && exact && open.
Definition stream_observe authenticated previous round used limit majority writer root expected verified value :=
  if authenticated && observation_frame previous round used limit
  then observe majority writer root expected verified value else None.

Theorem observation_stream_needs_fresh_authority authenticated previous round used limit majority writer root expected verified value output :
  stream_observe authenticated previous round used limit majority writer root expected verified value = Some output ->
  authenticated = true /\ previous < round /\ used < limit /\
  majority = true /\ writer = true /\ root = expected /\ verified = true /\ output = value.
Proof.
  unfold stream_observe, observation_frame.
  destruct (authenticated && ((previous <? round) && (used <? limit))) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [A [B C]].
  apply Nat.ltb_lt in B. apply Nat.ltb_lt in C.
  intro H. apply filesystem_observation_requires_majority_and_exact_selected_root in H.
  tauto.
Qed.

Theorem observation_stream_discards_incomplete_or_recalled complete exact open :
  keep_observation_stream complete exact open = true ->
  complete = true /\ exact = true /\ open = true.
Proof.
  unfold keep_observation_stream. repeat rewrite andb_true_iff. tauto.
Qed.

(* The provisional result is computed from the same observation fed to the
   digest. Comparing the complete digest and binding precedes publication. *)
Definition checked_observation binding (actual expected : nat) (private : observation) :=
  if binding && (actual =? expected) then Some private else None.

Theorem request_local_capture_needs_complete_digest binding actual expected private result :
  checked_observation binding actual expected private = Some result ->
  binding = true /\ actual = expected /\ result = private.
Proof.
  unfold checked_observation. destruct (binding && (actual =? expected)) eqn:E; [|discriminate].
  apply andb_true_iff in E as [B D]. apply Nat.eqb_eq in D. now intros [= <-].
Qed.

Print Assumptions request_local_capture_needs_complete_digest.
