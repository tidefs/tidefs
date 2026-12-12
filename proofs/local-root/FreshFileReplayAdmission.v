(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* One existing, empty inode, with no extents or reservation to convert.
   A Cut comes from the same authority as overwrite replay. Root and entry
   are exact identities (not just transaction or generation numbers). *)
Record Cut := {
  anchor : nat;
  entry : nat;
  inode : nat;
  base_version : nat;
  target_version : nat;
  new_bytes : list nat;
  new_allocation : nat
}.

Record FileView := {
  data_version : nat;
  bytes : list nat;
  size : nat;
  allocated : nat;
  dataset_used : nat
}.

Definition base c used : FileView :=
  {| data_version := base_version c; bytes := []; size := 0;
     allocated := 0; dataset_used := used |}.

Definition first_write c used : FileView :=
  {| data_version := target_version c; bytes := new_bytes c;
     size := length (new_bytes c); allocated := new_allocation c;
     dataset_used := used + new_allocation c |}.

Inductive Head := Absent | Unverified | Verified (cut : Cut).
Inductive Root := Before (identity : nat) | Folded (exact_coverage : Cut).
Definition cut_eq (x y : Cut) : {x = y} + {x <> y}.
Proof. decide equality; try apply Nat.eq_dec. apply list_eq_dec, Nat.eq_dec. Defined.

(* Verified means the chosen prefix, the exact base inode and immutable
   bytes, and the recovered allocation are all authenticated. Absent is
   also an observation; an unreadable head is not absence. The obligation
   to recover the held drain and build the real extent map is outside this
   model. Read-only and writable pre-fold views use the same interpreter. *)
Definition observe (c : Cut) (used : nat) (root : Root) (head : Head)
    : option FileView :=
  match root, head with
  | Before identity, Absent =>
      if identity =? anchor c then Some (base c used) else None
  | Before identity, Verified found =>
      if identity =? anchor c then
        if cut_eq c found then Some (first_write c used) else None
      else None
  | Folded covered, Absent =>
      if cut_eq c covered then Some (first_write c used) else None
  | Folded covered, Verified found =>
      if cut_eq c covered then
        if cut_eq found covered then Some (first_write c used) else None
      else None
  | _, Unverified => None
  end.

(* This is only the proposed Recoverable floor, not the current
   FinalLayout reply. Both seal and installation must name the same cut. *)
Definition recoverable_reply (asked installed : Cut) (head : Head) : bool :=
  match head with
  | Verified found => if cut_eq asked found then
      if cut_eq asked installed then true else false else false
  | _ => false
  end.

Theorem no_reply_for_bytes_without_verified_head c installed :
  recoverable_reply c installed Absent = false /\
  recoverable_reply c installed Unverified = false.
Proof. split; reflexivity. Qed.

Theorem ack_recovers_exact_size_bytes_and_usage c installed used head :
  recoverable_reply c installed head = true ->
  installed = c /\ head = Verified c /\
  observe c used (Before (anchor c)) head = Some (first_write c used).
Proof.
  destruct head as [| |found]; try discriminate.
  cbn [recoverable_reply]. destruct (cut_eq c found) as [<-|]; try discriminate.
  destruct (cut_eq c installed) as [<-|]; try discriminate.
  intros _. repeat split. cbn [observe]. rewrite Nat.eqb_refl.
  destruct (cut_eq c c); congruence.
Qed.

Theorem repair_write_not_needed_to_observe_selected c used :
  observe c used (Before (anchor c)) (Verified c) = Some (first_write c used).
Proof.
  cbn [observe]. rewrite Nat.eqb_refl. destruct (cut_eq c c); congruence.
Qed.

Theorem unrelated_cut_cannot_stand_in_for_covered c other used :
  c <> other -> observe c used (Folded other) (Verified c) = None.
Proof. intro H. cbn [observe]. destruct (cut_eq c other); congruence. Qed.

Theorem a_different_root_without_exact_coverage_cannot_consume c used selected :
  selected <> anchor c -> observe c used (Before selected) (Verified c) = None.
Proof.
  intro H. cbn [observe]. apply Nat.eqb_neq in H. now rewrite H.
Qed.

Inductive FoldStep := Materialized | Selected | Retired.
Definition at_step c step :=
  match step with
  | Materialized => (Before (anchor c), Verified c)
  | Selected => (Folded c, Verified c)
  | Retired => (Folded c, Absent)
  end.

Theorem selected_fold_and_retirement_do_not_replay_twice c used step :
  let '(root, head) := at_step c step in
  observe c used root head = Some (first_write c used).
Proof.
  destruct step; cbn [at_step observe]; try rewrite Nat.eqb_refl;
    destruct (cut_eq c c); congruence.
Qed.

Theorem retiring_before_selection_loses_the_acknowledged_view c used :
  size (first_write c used) <> 0 ->
  observe c used (Before (anchor c)) Absent <> Some (first_write c used).
Proof.
  intros Nonempty. cbn [observe]. rewrite Nat.eqb_refl.
  intro H. apply Nonempty. now injection H.
Qed.

Print Assumptions ack_recovers_exact_size_bytes_and_usage.
Print Assumptions repair_write_not_needed_to_observe_selected.
Print Assumptions a_different_root_without_exact_coverage_cannot_consume.
Print Assumptions selected_fold_and_retirement_do_not_replay_twice.
Print Assumptions retiring_before_selection_loses_the_acknowledged_view.
