(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* A map denotes the complete inode representation, including an empty
   map. None means the inode was absent. The two counters are independent
   of the map contents; neither is reconstructed by scanning the maps. *)
Section Undo.
Context {Map : Type}.
Definition table := nat -> option Map.
Record allocator := Allocator { maps : table; extent_id : nat; locator : nat }.
Record journal := Journal {
  saved : nat -> option (option Map);
  original_id : nat;
  original_locator : nat
}.

Definition begin (a : allocator) :=
  Journal (fun _ => None) (extent_id a) (locator a).
Definition remember (j : journal) (a : allocator) (i : nat) :=
  Journal (fun k => match saved j k with
           | Some prior => Some prior
           | None => if Nat.eqb k i then Some (maps a i) else None
           end) (original_id j) (original_locator j).
Definition restore (j : journal) (a : allocator) :=
  Allocator (fun k => match saved j k with
                      | Some prior => prior | None => maps a k end)
            (original_id j) (original_locator j).

Theorem untouched_start a : restore (begin a) a = a.
Proof. destruct a. reflexivity. Qed.

(* A failed operation may have made partial changes at i and advanced
   either counter. A repeated edit may not overwrite its first image. *)
Definition same_allocator (a b : allocator) :=
  (forall k, maps a k = maps b k) /\ extent_id a = extent_id b /\ locator a = locator b.

Theorem exact_after_one_more_edit j before after i :
  (forall k, k <> i -> maps before k = maps after k) ->
  same_allocator (restore (remember j before i) after) (restore j before).
Proof.
  intros Same. unfold same_allocator, restore, remember. cbn. split; [|now split].
  intro k. destruct (saved j k); [reflexivity|].
  destruct (Nat.eqb_spec k i); [now subst|]. symmetry. now apply Same.
Qed.

(* Whole replacement or a reader retaining the live image: freeze the
   current allocator before the first untracked change. Later rollback
   applies the earlier sparse undo to that image, not its successor. *)
Definition rollback (j : journal) (anchor : option allocator) (live : allocator) :=
  restore j (match anchor with Some a => a | None => live end).
Theorem anchored_rollback j at_cut later :
  rollback j (Some at_cut) later = rollback j None at_cut.
Proof. reflexivity. Qed.

Theorem detached_view_is_not_rewritten j prior live :
  (prior, rollback j (Some prior) live) = (prior, restore j prior).
Proof. reflexivity. Qed.

(* A failed threshold flush inside an older group restores the input to
   the triggering write, not the beginning of that older group. *)
Definition threshold_undo (prior : option allocator) (outer : allocator) :=
  match prior with Some a => a | None => outer end.
Theorem nested_refusal j before later :
  threshold_undo (Some before) (restore j later) = before.
Proof. reflexivity. Qed.
Theorem fresh_refusal j before later :
  restore j later = before -> threshold_undo None (restore j later) = before.
Proof. intros E. exact E. Qed.
End Undo.
Print Assumptions untouched_start.
Print Assumptions exact_after_one_more_edit.
Print Assumptions anchored_rollback.
Print Assumptions detached_view_is_not_rewritten.
Print Assumptions nested_refusal.
Print Assumptions fresh_refusal.
