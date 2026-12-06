(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.
(* A caller lends a slice, not permission to extend the descriptor's range.
   No storage action is available without the full requested prefix. *)
Definition window {A:Type} want (xs:list A) :=
 if want <=? length xs then Some (firstn want xs) else None.
Theorem granted_exact {A} want (xs ys:list A) : window want xs=Some ys <->
 length ys=want /\ xs=ys++skipn want xs.
Proof. unfold window; destruct (Nat.leb_spec0 want (length xs)) as [L|L].
 - split.
   + intros [= <-]; rewrite firstn_length,Nat.min_l by lia. split; [reflexivity|symmetry;apply firstn_skipn].
   + intros [H E]; f_equal. rewrite E at 1. rewrite <- H, firstn_app, firstn_all, Nat.sub_diag. now rewrite app_nil_r.
 - split;[discriminate|intros [H E];apply (f_equal (@length A)) in E;rewrite app_length in E;lia]. Qed.
Lemma short_refused {A} want (xs:list A) : window want xs=None <-> length xs<want.
Proof. unfold window; destruct (Nat.leb_spec0 want (length xs)); intuition (lia || discriminate). Qed.
Lemma read_tail_untouched {A} want (xs ys reply:list A) : window want xs=Some ys ->
 length reply=want -> skipn want (reply++skipn want xs)=skipn want xs.
Proof. intros _ <-. rewrite skipn_app,skipn_all,Nat.sub_diag; reflexivity. Qed.
