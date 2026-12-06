(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
Import ListNotations.
(* A quiescent directory tree. [below] is component descent, not '..' or
   symlink resolution. An empty directory cannot hide an admitted member,
   including at its own root: admission of the backing leaf is the member
   layer's responsibility. We need no model of its accepted file types here. *)
Inductive node := Leaf | Dir (children:list node).
Inductive below : node -> list nat -> node -> Prop :=
| here n : below n [] n
| down children i child path n : nth_error children i=Some child -> below child path n ->
                                 below (Dir children) (i::path) n.
Lemma empty_subtree p n : below (Dir []) p n -> n=Dir [].
Proof. intro H; inversion H; subst; auto. destruct i; discriminate. Qed.
Theorem empty_cannot_cover_member p : ~ below (Dir []) p Leaf.
Proof. intro B. discriminate (empty_subtree _ _ B). Qed.
Inductive listing (E:Type) := Empty | HasEntry | Unreadable (e:E).
Arguments Empty {E}. Arguments HasEntry {E}. Arguments Unreadable {E}.
Inductive decision (E:Type) := CheckNamedMember | Occupied | ListingError (e:E).
Arguments CheckNamedMember {E}. Arguments Occupied {E}. Arguments ListingError {E}.
Definition check {E} (first:listing E) := match first with
| Empty=>CheckNamedMember | HasEntry=>Occupied | Unreadable e=>ListingError e end.
Theorem enter_only_after_empty {E} (first:listing E): check first=CheckNamedMember <-> first=Empty.
Proof. destruct first; simpl; split; congruence. Qed.
Theorem preserves_listing_error {E} (first:listing E) e : check first=ListingError e <-> first=Unreadable e.
Proof. destruct first; simpl; split; congruence. Qed.
