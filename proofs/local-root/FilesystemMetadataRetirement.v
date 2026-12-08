(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* The filesystem produces exact candidate keys. Current and held manifests
   have already been authenticated and flattened. Pool evidence and physical
   holds are separate checks. The old inventory does not mutate while staging.
   These abstract sets do not establish completeness of the Rust walk, media
   integrity, or persistence of the selector. *)
Section Retirement.
Context {Key : Type}.
Variables pending protected exact_pair held : Key -> bool.

Definition eligible k := pending k && negb (protected k)
                                      && exact_pair k && negb (held k).
Definition selected_inventory (selected : bool) (old : list (Key * bool)) :=
  if selected then filter (fun record => negb (eligible (fst record))) old else old.
Definition queue_after (selected : bool) (k : Key) :=
  pending k && negb (selected && eligible k).

Theorem no_selection_keeps_inventory_and_queue old k :
  selected_inventory false old = old /\ queue_after false k = pending k.
Proof. unfold selected_inventory, queue_after; now destruct (pending k). Qed.

(* The second field distinguishes payload from receipt; both records share
   the same retirement decision. *)
Theorem selected_pair_absent old k part :
  eligible k = true -> ~ In (k, part) (selected_inventory true old).
Proof. intros E I. apply filter_In in I as [_ K]. cbn in K. now rewrite E in K. Qed.

Theorem selected_protected_or_held_remains old k part :
  (protected k = true \/ held k = true) -> In (k, part) old ->
  In (k, part) (selected_inventory true old).
Proof.
  intros [P | H] I; apply filter_In; split; auto;
    unfold eligible; cbn; try rewrite P; try rewrite H;
    destruct (pending k), (protected k), (exact_pair k); reflexivity.
Qed.

Theorem selected_ack_never_loses_payload_or_receipt old k :
  pending k = true -> queue_after true k = false ->
  forall part, ~ In (k, part) (selected_inventory true old).
Proof.
  unfold queue_after. intros P A part. rewrite P in A. cbn in A.
  apply negb_false_iff in A. now apply selected_pair_absent.
Qed.

Theorem surviving_queue_entry_is_safe_to_retry old k part :
  eligible k = true ->
  selected_inventory true (selected_inventory true old) = selected_inventory true old /\
  ~ In (k, part) (selected_inventory true old).
Proof.
  intros E. split; [|now apply selected_pair_absent].
  unfold selected_inventory. induction old as [|[key role] rest IH]; simpl; auto.
  destruct (eligible key) eqn:K; simpl; try rewrite K; simpl; now rewrite IH.
Qed.
End Retirement.
