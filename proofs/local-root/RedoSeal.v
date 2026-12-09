(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia String.
Import ListNotations.

(* A writer never starts a second candidate without confirming the first or
   recovering under exclusive custody. Hash equality denotes exact bytes.
   Filesystem/barrier contract: returning success stabilizes both seals and
   every admitted frame; retiring a root cannot alter the prior protected two. *)
Definition slots := 3%nat.
Definition slot (g:nat) := (g mod slots)%nat.
Theorem next_slot_disjoint g : slot (S g) <> slot g /\ slot (S (S g)) <> slot g.
Proof.
  unfold slot, slots.
  pose proof (Nat.mod_upper_bound g 3 ltac:(discriminate)) as B.
  assert (Cases: g mod 3 = 0 \/ g mod 3 = 1 \/ g mod 3 = 2) by lia.
  split.
  - replace (S g) with (g + 1)%nat by lia.
    rewrite (Nat.Div0.add_mod g 1 3).
    destruct Cases as [H|[H|H]]; rewrite H; vm_compute; discriminate.
  - replace (S (S g)) with (g + 2)%nat by lia.
    rewrite (Nat.Div0.add_mod g 2 3).
    destruct Cases as [H|[H|H]]; rewrite H; vm_compute; discriminate.
Qed.

(* Whole-copy validation, not a combination of a valid header on one side
   and valid payload on the other. The exact payload is checked before the
   canonical graph walker can select that generation. *)
Definition complete := andb.

(* Both sectors were freshly read at the same relative slot. The decoder
   has no side-dependent input. Copy equality does not check either
   sector's associated frame payload. *)
Definition decode_pair {A : Type} (decode : list nat -> A) primary backup :=
  let first := decode primary in
  (first, if list_eq_dec Nat.eq_dec primary backup then first else decode backup).

Theorem shared_header_decode_preserves_both_observations {A : Type}
    (decode : list nat -> A) primary backup :
  decode_pair decode primary backup = (decode primary, decode backup).
Proof.
  unfold decode_pair. destruct (list_eq_dec Nat.eq_dec primary backup) as [-> | _]; reflexivity.
Qed.
Definition select g hp dp hb db :=
  if orb (complete hp dp) (complete hb db) then S g else g.
Theorem exact_successor g hp dp hb db : select g hp dp hb db = S g <->
  (hp = true /\ dp = true) \/ (hb = true /\ db = true).
Proof. unfold select, complete; destruct hp,dp,hb,db; simpl; intuition (try discriminate; lia). Qed.
Theorem partial_copies_keep_prior g hp hb : select g hp false hb false = g.
Proof. now destruct hp,hb. Qed.
Theorem confirmed_survives g : select g true true true true = S g.
Proof. reflexivity. Qed.
Theorem either_matching_seal_suffices g h d :
  select g true true h d = S g /\ select g h d true true = S g.
Proof. now destruct h,d. Qed.

Local Open Scope string_scope.
Definition rust_offset_with {A:Type} (place:A->A->A) start ring := place start ring.
Definition rust_offset := rust_offset_with
 (fun start ring => "(" ++ start ++ " + SLOT_BLOCKS * (g.get() % " ++ ring ++ ")) * BLOCK") "START_BLOCK" "SLOTS".
Redirect "redo-offset" Eval vm_compute in rust_offset.

Definition rust_slots := if Nat.eqb slots 3 then "3" else "model slot count changed without updating the bound".
Redirect "redo-slots" Eval vm_compute in rust_slots.

(* Stores in this order: complete backup package, primary header, then the
   lower barrier. Readback tests the complete backup and exact header. The
   next candidate must not use a failed attempt's custody/receipt. A failed
   receipt does not imply the candidate is absent from media. *)
Definition seal_steps backup primary barrier verify_b verify_p : list bool :=
  [backup; primary; barrier; verify_b; verify_p].
Definition seal_receipt backup primary barrier verify_b verify_p :=
  forallb (fun x => x) (seal_steps backup primary barrier verify_b verify_p).

Theorem seal_receipt_exact backup primary barrier verify_b verify_p :
  seal_receipt backup primary barrier verify_b verify_p = true <->
  backup = true /\ primary = true /\ barrier = true /\
  verify_b = true /\ verify_p = true.
Proof. unfold seal_receipt, seal_steps. cbn. now rewrite !andb_true_iff. Qed.

Theorem cut_after_backup_can_select_without_receipt g :
  seal_receipt true false false false false = false /\
  select g false false true true = S g.
Proof. split; reflexivity. Qed.

Theorem cut_inside_backup_preserves_prior g :
  seal_receipt false false false false false = false /\
  select g false false true false = g.
Proof. split; reflexivity. Qed.
