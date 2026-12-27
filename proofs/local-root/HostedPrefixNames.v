(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool.
Import ListNotations.

Record pair := { body : nat; receipt : nat }.
Definition pair_names p := [body p; receipt p].
Definition frames rows tail := concat (map pair_names rows) ++ tail.
Definition exclusion rows tail reserved := frames rows tail ++ reserved.

Theorem pair_both_excluded rows tail reserved p :
  In p rows -> In (body p) (exclusion rows tail reserved) /\
               In (receipt p) (exclusion rows tail reserved).
Proof.
  intro H.
  assert (Hin : forall k, In k (pair_names p) -> In k (exclusion rows tail reserved)).
  { intros k Hk. unfold exclusion, frames. apply in_or_app; left.
    apply in_or_app; left. apply in_concat. exists (pair_names p).
    split; [now apply in_map | exact Hk]. }
  split; apply Hin; simpl; auto.
Qed.

Theorem reserved_excludes_without_appending rows tail reserved k :
  In k reserved -> In k (exclusion rows tail reserved).
Proof. intro H. unfold exclusion. apply in_or_app; now right. Qed.

Inductive phase := Unstaged | Staged | Posted | Joined | Refused | Fenced.
Inductive edge : phase -> phase -> Prop :=
| stage_unique (names : list nat) : NoDup names -> edge Unstaged Staged
| offer : edge Staged Posted
| verify_original_barrier : edge Posted Joined
| verified_zero_effect : edge Posted Refused
| abandon p : edge p Fenced.

Theorem names_remain_unique_at_staging (names : list nat) :
  NoDup names -> forall k, In k names -> count_occ Nat.eq_dec names k = 1.
Proof.
  intro H. induction H as [|a rest Hnot Hnd IH]; intros k Hin.
  - contradiction.
  - simpl in *. destruct (Nat.eq_dec a k) as [-> | Hneq].
    + rewrite (proj1 (count_occ_not_In Nat.eq_dec rest k) Hnot). reflexivity.
    + destruct Hin as [Heq | Hr]; [contradiction | now apply IH].
Qed.

Theorem no_join_from_an_unposted_image p : edge p Joined -> p = Posted.
Proof. intro H. inversion H. reflexivity. Qed.

(* The Store checks custody of the append frontier, not the new key or
   the generic selector bit. A canonical or mirror suffix can already have
   advanced the in-memory cursor, but ordinary append still cannot cross it. *)
Module HeldFrontier.
Inductive hold := Free | Prefix (ticket : nat) | Canonical (ticket : nat)
  | MirrorTail (ticket : nat).
Definition local_append h (_key : nat) :=
  match h with Free => true | _ => false end.
Definition owner h :=
  match h with Free => None | Prefix t | Canonical t | MirrorTail t => Some t end.
Definition release h presented terminal :=
  match owner h with
  | Some t => if Nat.eqb t presented && terminal then Free else h
  | None => h
  end.

Theorem held_frontier_blocks_every_key h ticket k :
  owner h = Some ticket -> local_append h k = false.
Proof. destruct h; simpl; congruence. Qed.

Theorem abandonment_does_not_release h ticket : release h ticket false = h.
Proof.
  unfold release. destruct h as [|t|t|t]; cbn [owner];
    try rewrite andb_false_r; reflexivity.
Qed.

Theorem exact_terminal_releases h ticket k :
  owner h = Some ticket -> local_append (release h ticket true) k = true.
Proof. intro H. unfold release. rewrite H, Nat.eqb_refl. reflexivity. Qed.
End HeldFrontier.

Print Assumptions pair_both_excluded.
Print Assumptions reserved_excludes_without_appending.
Print Assumptions names_remain_unique_at_staging.
Print Assumptions no_join_from_an_unposted_image.
