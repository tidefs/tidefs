(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

(* One already-open regular inode. Keys are interned full names, including
   their namespace. The caller handles name validation and admission. *)
Section Attrs.
Context {value : Type}.
Definition table := nat -> option value.
Definition vacant : table := fun _ => None.
Definition assign (s : table) k v : table := fun j => if k =? j then v else s j.
Inductive set_mode := Upsert | CreateOnly | ReplaceOnly.
Inductive edit := SetValue (mode : set_mode) (v : value) | Remove.
Inductive fault := InvalidName | Missing | Exists | Denied.

Definition set_conflict mode (old : option value) :=
  match mode, old with
  | CreateOnly, Some _ => Some Exists
  | ReplaceOnly, None => Some Missing
  | _, _ => None
  end.
Definition change (s : table) (name : option nat) (action : edit) (admitted : bool) : option fault * table :=
  match name with
  | None => (Some InvalidName, s)
  | Some k => match action with
    | SetValue mode v => match set_conflict mode (s k) with
      | Some f => (Some f, s)
      | None => if admitted then (None, assign s k (Some v)) else (Some Denied, s) end
    | Remove => match s k with None => (Some Missing, s)
      | Some _ => if admitted then (None, assign s k None) else (Some Denied, s) end
    end
  end.

Theorem refuse_unchanged s name action admitted f next :
  change s name action admitted = (Some f, next) -> next = s.
Proof.
  destruct name as [k|], action as [mode v|], admitted; cbn;
    try destruct mode; try destruct (s k); cbn [set_conflict]; congruence.
Qed.

Theorem set_changes_only_one s k v j :
  snd (change s (Some k) (SetValue Upsert v) true) j =
  if k =? j then Some v else s j.
Proof. reflexivity. Qed.

Theorem create_existing_is_refused s k old v admitted : s k = Some old ->
  change s (Some k) (SetValue CreateOnly v) admitted = (Some Exists, s).
Proof. intros E. cbn. now rewrite E. Qed.

Theorem replace_missing_is_refused s k v admitted : s k = None ->
  change s (Some k) (SetValue ReplaceOnly v) admitted = (Some Missing, s).
Proof. intros E. cbn. now rewrite E. Qed.

Theorem replace_existing_keeps_other_bindings s k old v j : s k = Some old ->
  snd (change s (Some k) (SetValue ReplaceOnly v) true) j =
  if k =? j then Some v else s j.
Proof. intros E. cbn. now rewrite E. Qed.

Theorem remove_changes_only_one s k j v : s k = Some v ->
  snd (change s (Some k) Remove true) j = if k =? j then None else s j.
Proof. intros E. cbn. now rewrite E. Qed.

Definition select (keys : list nat) (s : table) :=
  filter (fun k => match s k with Some _ => true | None => false end) keys.
Theorem list_exact keys s k : In k (select keys s) <-> In k keys /\ exists v, s k = Some v.
Proof.
  unfold select; rewrite filter_In; destruct (s k); split;
    intros [I A]; split; auto; try discriminate; eauto.
  destruct A as [? E]; discriminate.
Qed.

(* Removing an admitted batch cannot remove an unrelated binding, including
   the anchor that the row carries through insertion and removal at scale. *)
Definition clear keys (s : table) :=
  fold_left (fun state k => snd (change state (Some k) Remove true)) keys s.
Theorem clear_preserves_other keys s j : ~ In j keys -> clear keys s j = s j.
Proof.
  revert s; induction keys as [|k ks IH]; intros s H; [reflexivity|].
  cbn [clear fold_left]; fold (clear ks); rewrite IH by (intro I; apply H; now right).
  cbn [change]; destruct (s k) eqn:E; [|reflexivity].
  unfold snd, assign. destruct (Nat.eqb_spec k j); [subst; exfalso; apply H; now left|reflexivity].
Qed.
Theorem clear_removes_selected keys s j : In j keys -> clear keys s j = None.
Proof.
  revert s; induction keys as [|k ks IH]; intros s H; [contradiction|].
  cbn [clear fold_left]; fold (clear ks).
  destruct (in_dec Nat.eq_dec j ks) as [Present|Absent]; [now apply IH|].
  rewrite clear_preserves_other by exact Absent.
  destruct H as [->|H]; [|contradiction].
  cbn [change]; destruct (s j) eqn:E; [unfold snd, assign; now rewrite Nat.eqb_refl|exact E].
Qed.
End Attrs.

(* Model the admitted row schedule symbolically; a Zeroes count stands for
   every byte in the long value, not just its length. This plan has no
   embedded platform capacity promise. *)
Inductive fixture_value := Fish | Fish3 | Fish2 | Numbered (n : nat) | Zeroes (size : nat) | Digit0 | Ones (size : nat).
Definition add (s : @table fixture_value) k v := snd (change s (Some k) (SetValue Upsert v) true).
Definition remove (s : @table fixture_value) k := snd (change s (Some k) Remove true).
Definition record keys (s : @table fixture_value) := map (fun k => (k, s k)) (select keys s).
Definition snapshots count long :=
  let numbered := seq 3 count in
  let keys := 0 :: 1 :: 2 :: numbered in
  let one := add vacant 0 Fish in
  let replaced := add one 0 Fish3 in
  let two := add replaced 1 Fish2 in
  let anchor := remove two 0 in
  let full := fold_left (fun s i => add s i (Numbered (i-3))) numbered anchor in
  let drained := clear numbered full in
  let big := add drained 2 (Zeroes long) in
  map (record keys) [vacant; one; replaced; two; anchor; full; drained; big; remove big 2].

(* generic/097: equal suffixes in separate namespaces have distinct keys.
   Reopen starts with the saved map; this does not model its persistence. *)
Inductive namespace_value := Beige | Pizza | Marone | Whack.
Definition namespace_fixture : @table namespace_value :=
  fold_left (fun s '(k, v) => snd (change s (Some k) (SetValue Upsert v) true))
    [(2, Marone); (0, Beige); (1, Pizza); (3, Whack)] vacant.

Example namespace_fixture_exact :
  select [0; 1; 2; 3; 4] namespace_fixture = [0; 1; 2; 3] /\
  map namespace_fixture [0; 1; 2; 3; 4] =
    [Some Beige; Some Pizza; Some Marone; Some Whack; None].
Proof. repeat split; reflexivity. Qed.

Example removing_trusted_preserves_user_image :
  let after_colour := clear [2] namespace_fixture in
  let after_noise := clear [3] after_colour in
  map after_colour [0; 1; 2; 3] = [Some Beige; Some Pizza; None; Some Whack] /\
  map after_noise [0; 1; 2; 3] = [Some Beige; Some Pizza; None; None].
Proof. split; reflexivity. Qed.

(* generic/486 creates one ASCII '0', closes the descriptor, then replaces
   it with ASCII '1' bytes. Descriptor reopen does not change the live map.
   The model does not assert that a short-form storage conversion happens. *)
Definition replace_images size :=
  let first := snd (change vacant (Some 0) (SetValue CreateOnly Digit0) true) in
  let after := snd (change first (Some 0) (SetValue ReplaceOnly (Ones size)) true) in
  (record [0] first, record [0] after).

Theorem replace_images_exact size :
  replace_images size = ([(0, Some Digit0)], [(0, Some (Ones size))]).
Proof. reflexivity. Qed.

(* generic/037 permits either complete value at each observation. The
   admitted update is one step, not a remove followed by a set. No global
   order of overlapping read and write syscalls is inferred from this check. *)
From Stdlib Require Import String.
Local Open Scope string_scope.
Definition value_a := "foobar".
Definition value_b := "rabbit_hole".
Definition permitted v := String.eqb v value_a || String.eqb v value_b.
Definition complete v := match v with Some data => permitted data | None => false end.

Theorem complete_exact v : complete v = true <-> v = Some value_a \/ v = Some value_b.
Proof.
  destruct v as [data|]; cbn [complete]; [|split; intuition discriminate].
  unfold permitted; rewrite orb_true_iff, !String.eqb_eq; intuition congruence.
Qed.

Definition replace_history k (s : @table string) values :=
  fold_left (fun state v => snd (change state (Some k) (SetValue Upsert v) true)) values s.

Theorem admitted_history_keeps_complete k s values : complete (s k) = true ->
  Forall (fun v => permitted v = true) values -> complete (replace_history k s values k) = true.
Proof.
  intros A H. revert s A; induction H as [|v rest V All IH]; intros s A; [exact A|].
  cbn [replace_history fold_left]; fold (replace_history k).
  apply IH. rewrite set_changes_only_one, Nat.eqb_refl. exact V.
Qed.

Corollary admitted_history_keeps_listed k s values keys : complete (s k) = true ->
  Forall (fun v => permitted v = true) values -> In k keys ->
  In k (select keys (replace_history k s values)).
Proof.
  intros A V I. apply list_exact; split; [exact I|].
  pose proof (admitted_history_keeps_complete k s values A V) as E.
  apply complete_exact in E.
  destruct E; eauto.
Qed.

Definition accept_reads count values :=
  (List.length values =? count)%nat && forallb complete values.
Theorem accept_reads_exact count values : accept_reads count values = true <->
  List.length values = count /\ Forall (fun v => v = Some value_a \/ v = Some value_b) values.
Proof.
  unfold accept_reads. rewrite andb_true_iff, Nat.eqb_eq, forallb_forall, Forall_forall.
  setoid_rewrite complete_exact. reflexivity.
Qed.
