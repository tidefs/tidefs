(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Resolution.
Context {key bytes : Type}.
(* A key here includes the exact role and content identity. The base reader
   only returns bytes authenticated by the named, retained destination base.
   Sender receipt generations are not authority on the destination. *)
Variables (incoming retained : key -> option bytes).
Definition resolve k := match incoming k with Some b => Some b | None => retained k end.
Fixpoint read_chunks (ks : list key) : option (list bytes) :=
  match ks with
  | nil => Some nil
  | k :: ks => match resolve k, read_chunks ks with
               | Some b, Some bs => Some (b :: bs) | _, _ => None end
  end.
Theorem complete_exact ks bs : read_chunks ks = Some bs <->
  Forall2 (fun k b => incoming k = Some b \/ (incoming k = None /\ retained k = Some b)) ks bs.
Proof.
  induction ks as [|k ks IH] in bs |- *; destruct bs as [|b bs]; simpl.
  - split; constructor.
  - split; [discriminate|inversion 1].
  - unfold resolve; destruct (incoming k), (retained k), (read_chunks ks); split; try discriminate; inversion 1.
  - unfold resolve. split.
    + destruct (incoming k) eqn:S; [|destruct (retained k) eqn:B];
      destruct (read_chunks ks) eqn:R; try discriminate; intros E; inversion E; subst;
      constructor; auto; apply IH; reflexivity.
    + intros E. inversion E as [| ? ? ? ? H T]; subst.
      apply IH in T. rewrite T. destruct H as [S|[S B]]; now rewrite S; try rewrite B.
Qed.
End Resolution.
