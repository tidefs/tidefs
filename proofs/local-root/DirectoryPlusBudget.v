From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* The wire builder supplies each aligned length. A row stands for an
   immutable position/cookie, optional lookup reference, and its attribute
   resolution result. The adapter processes one request on ingress. *)
Record row := Row { bytes : nat; valid : bool; lookup : bool }.
Fixpoint fitting budget rows :=
  match rows with
  | [] => []
  | r :: tail =>
      if bytes r <=? budget then r :: fitting (budget - bytes r) tail else []
  end.
Fixpoint total rows :=
  match rows with [] => 0 | r :: tail => bytes r + total tail end.

Theorem fitting_is_ordered_prefix budget rows :
  exists rest, rows = fitting budget rows ++ rest.
Proof.
  revert budget. induction rows as [|r tail IH]; intro budget; simpl.
  - now exists [].
  - destruct (bytes r <=? budget).
    + destruct (IH (budget - bytes r)) as [rest E]. exists rest.
      simpl. now f_equal.
    + now exists (r :: tail).
Qed.

Theorem fitting_obeys_wire_budget budget rows : total (fitting budget rows) <= budget.
Proof.
  revert budget. induction rows as [|r tail IH]; intro budget; simpl; [lia|].
  destruct (bytes r <=? budget) eqn:E; simpl; [|lia].
  apply Nat.leb_le in E. specialize (IH (budget - bytes r)). lia.
Qed.

Definition publish budget rows (delivered : bool) :=
  let page := fitting budget rows in
  if forallb valid page then
    if delivered then Some (page, filter lookup page) else None
  else None.

Theorem refused_fit_cannot_publish budget rows r delivered :
  In r (fitting budget rows) -> valid r = false -> publish budget rows delivered = None.
Proof.
  intros H Bad. unfold publish. destruct (forallb valid (fitting budget rows)) eqn:All;
    [|reflexivity]. apply forallb_forall with (x := r) in All; congruence.
Qed.

Theorem failed_delivery_has_no_refs budget rows : publish budget rows false = None.
Proof. unfold publish. now destruct (forallb valid (fitting budget rows)). Qed.

Theorem success_accounts_only_the_delivered_children budget rows page refs :
  publish budget rows true = Some (page, refs) ->
  page = fitting budget rows /\ refs = filter lookup page.
Proof.
  unfold publish. destruct (forallb valid (fitting budget rows)); [|discriminate].
  now intro H; inversion H.
Qed.

(* A row past capacity does not introduce a premature cookie/attribute error. *)
Theorem suffix_cannot_change_full_reply budget rows r suffix :
  total rows <= budget -> budget < total rows + bytes r ->
  fitting budget (rows ++ r :: suffix) = rows.
Proof.
  revert budget. induction rows as [|x tail IH]; intros budget Fits Full; simpl in *.
  - apply Nat.leb_gt in Full. now rewrite Full.
  - assert (E : (bytes x <=? budget) = true) by (apply Nat.leb_le; lia).
    rewrite E. f_equal. apply IH; lia.
Qed.

Print Assumptions fitting_is_ordered_prefix.
Print Assumptions fitting_obeys_wire_budget.
Print Assumptions refused_fit_cannot_publish.
Print Assumptions failed_delivery_has_no_refs.
Print Assumptions success_accounts_only_the_delivered_children.
Print Assumptions suffix_cannot_change_full_reply.

(* Only a real child on the fixed host mount borrows the reusable reply
   lifetimes. Page fitting and publication of lookup references are unchanged. *)
Definition plus_lifetime (fixed_host child : bool) (ordinary reusable : nat * nat) :=
  if andb fixed_host child then reusable else ordinary.

Theorem other_plus_rows_keep_lifetime fixed_host child ordinary reusable :
  fixed_host = false \/ child = false ->
  plus_lifetime fixed_host child ordinary reusable = ordinary.
Proof. intros [H | H]; unfold plus_lifetime; rewrite H; destruct fixed_host; reflexivity. Qed.

Theorem fixed_plus_child_uses_lookup_and_stat_lifetimes ordinary reusable :
  plus_lifetime true true ordinary reusable = reusable.
Proof. reflexivity. Qed.

Print Assumptions other_plus_rows_keep_lifetime.
Print Assumptions fixed_plus_child_uses_lookup_and_stat_lifetimes.
