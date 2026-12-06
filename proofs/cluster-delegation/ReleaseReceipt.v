(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.
(* A key denotes the complete return (including certificate and recall round).
   Events are committed apply events, not calls, flushes or failed proposals.
   Eviction may lose an ACK but can never manufacture one. *)
Inductive event := Unrelated | Close (round:nat) | Returned (key slot:nat).
Definition receipt := (nat*nat)%type.
Definition apply cap (h:list receipt) e := match e with
 | Returned k i => firstn cap ((k,i)::h) | _=>h end.
Fixpoint cache cap es := match es with []=>[] | e::older=>apply cap (cache cap older) e end.
Definition lookup key (h:list receipt) := find (fun r=>fst r =? key) h.
Lemma firstn_old {A} n (xs:list A) x : In x (firstn n xs) -> In x xs.
Proof. revert xs. induction n; intros [|y ys]; simpl; intuition auto. Qed.
Lemma retained_was_committed cap es k i : In (k,i) (cache cap es) -> In (Returned k i) es.
Proof. induction es as [|e es IH]; simpl; [tauto|]. destruct e; simpl.
 - intro H. right; now apply IH.
 - intro H. right; now apply IH.
 - intro H. apply firstn_old in H as [E|H].
   + injection E as -> ->; now left.
   + right; now apply IH. Qed.
Theorem ack_requires_exact_release cap es k r : lookup k (cache cap es)=Some r ->
 fst r=k /\ In (Returned k (snd r)) es.
Proof. unfold lookup. intro H. apply find_some in H as [I E]. apply Nat.eqb_eq in E.
 destruct r; simpl in *; subst. split;auto. eapply retained_was_committed; eauto. Qed.
Theorem closing_does_not_ack cap es k round : lookup k (cache cap (Close round::es))=lookup k (cache cap es).
Proof. reflexivity. Qed.
