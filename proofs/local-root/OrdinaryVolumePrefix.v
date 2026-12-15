(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Each value stands for one exact 4 KiB block. The abstract media-admission
   boundary has already classified I/O failure, checked the selector pair,
   and verified the full production identity of each selected record.
   Block addresses are ordinals within the verified volume geometry. *)
Definition BlockMap := nat -> nat.
Definition Edit := (nat * nat)%type.
Definition put (base : BlockMap) (e : Edit) : BlockMap :=
  fun ordinal => if Nat.eqb ordinal (fst e) then snd e else base ordinal.
Definition apply_prefix (base : BlockMap) (edits : list Edit) : BlockMap :=
  fold_left put edits base.

(* The fields refine the independently checked Pool, dataset, base,
   span lifetime, and exact ordered cut. The latter is not just a count
   or the digest of the final overwrite; superseded records are bound. *)
Record Key := { pool : nat; volume : nat; base_birth : nat;
                window : nat; prefix : nat }.
Definition key_eq (a b : Key) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Inductive Head := Absent | Damaged | Verified (key : Key) (edits : list Edit).
Inductive Root := Base (birth : nat) (map : BlockMap) | Covered (key : Key) (map : BlockMap).

(* `required` comes from selected authority, not from scanning a slot.
   A still-selected prefix must validate even at the exact covering root.
   Once the authority has retired the bound, only the checked folded map
   supplies bytes; a prepared tail must not be passed as a selected head. *)
Definition open_view (root : Root) (required : option Key) (head : Head)
  : option BlockMap :=
  match root, required, head with
  | Base _ map, None, Absent | Covered _ map, None, Absent => Some map
  | Base birth map, Some want, Verified found edits =>
      if key_eq want found then
        if birth =? base_birth want then Some (apply_prefix map edits) else None
      else None
  | Covered covered map, Some want, Verified found _ =>
      if key_eq want found then if key_eq want covered then Some map else None else None
  | _, _, _ => None
  end.

Theorem no_fallback_on_missing_selected_tail root key :
  open_view root (Some key) Absent = None.
Proof. now destruct root. Qed.

Theorem damaged_selected_prefix_refuses_even_after_fold root key :
  open_view root (Some key) Damaged = None.
Proof. now destruct root. Qed.

Theorem different_prefix_refuses root want found edits :
  want <> found -> open_view root (Some want) (Verified found edits) = None.
Proof. intros H. destruct root; simpl; destruct (key_eq want found); congruence. Qed.

Theorem a_different_base_birth_refuses birth want map edits :
  birth <> base_birth want ->
  open_view (Base birth map) (Some want) (Verified want edits) = None.
Proof. intros H. simpl. destruct (key_eq want want); [|congruence].
  now apply Nat.eqb_neq in H as ->. Qed.

Theorem a_different_covering_root_refuses covered want map edits :
  want <> covered ->
  open_view (Covered covered map) (Some want) (Verified want edits) = None.
Proof. intros H. simpl. destruct (key_eq want want); [|congruence].
  destruct (key_eq want covered); congruence. Qed.

Inductive FoldStage := BeforeSelection | AfterSelection | AfterRetirement.
Definition observe_fold base key edits stage :=
  let folded := Covered key (apply_prefix base edits) in
  let valid := Verified key edits in
  match stage with
  | BeforeSelection => open_view (Base (base_birth key) base) (Some key) valid
  | AfterSelection => open_view folded (Some key) valid
  | AfterRetirement => open_view folded None Absent
  end.

Theorem every_fold_cut_reopens_the_same_volume base key edits stage :
  observe_fold base key edits stage = Some (apply_prefix base edits).
Proof. destruct stage; simpl; try reflexivity;
  destruct (key_eq key key); try congruence. now rewrite Nat.eqb_refl. Qed.

Theorem ordered_last_write_wins base edits ordinal data :
  apply_prefix base (edits ++ [(ordinal, data)]) ordinal = data.
Proof. unfold apply_prefix. rewrite fold_left_app. simpl. unfold put. now rewrite Nat.eqb_refl. Qed.

Theorem unrelated_blocks_are_carried base edits ordinal :
  Forall (fun e => fst e <> ordinal) edits -> apply_prefix base edits ordinal = base ordinal.
Proof.
  revert base. induction edits as [| e rest IH]; intros base H; [reflexivity|].
  inversion H as [| ? ? Hneq Hrest]; subst. unfold apply_prefix in *; simpl.
  rewrite (IH (put base e) Hrest). unfold put.
  apply Nat.eqb_neq in Hneq. rewrite Nat.eqb_sym, Hneq. reflexivity.
Qed.

(* Charge placement/records and fold/retirement conservatively in one
   resource at a time; the implementation must satisfy every dimension.
   `hold` is the maximum remaining cost for the enlarged exact prefix, not
   the cost measured on a convenient small map. *)
Definition admission used append hold cap := Nat.leb (used + append + hold) cap.
Theorem admitted_append_never_spends_fold_reserve used append hold cap :
  admission used append hold cap = true -> hold <= cap - (used + append).
Proof. unfold admission; rewrite Nat.leb_le; lia. Qed.

Print Assumptions no_fallback_on_missing_selected_tail.
Print Assumptions damaged_selected_prefix_refuses_even_after_fold.
Print Assumptions different_prefix_refuses.
Print Assumptions a_different_base_birth_refuses.
Print Assumptions a_different_covering_root_refuses.
Print Assumptions every_fold_cut_reopens_the_same_volume.
Print Assumptions ordered_last_write_wins.
Print Assumptions unrelated_blocks_are_carried.
Print Assumptions admitted_append_never_spends_fold_reserve.
