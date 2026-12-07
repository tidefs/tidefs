(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Import ListNotations.

(* The owner has already accepted an immutable, complete image of a new
   file. Each CPU job owns one ordered index and only borrows its bytes.
   Encode models the unchanged codec and digest; nothing here allocates an
   object, reserves a receipt, changes a root, or acknowledges a write. *)
Section Preparation.
  Context {encoded : Type}.
  Variable encode : nat -> list N -> option encoded.
  Definition job := (nat * list N)%type.

  Definition prepare (j : job) : option (option (nat * encoded)) :=
    let '(index, bytes) := j in
    if forallb (N.eqb 0) bytes then Some None
    else option_map (fun value => Some (index, value)) (encode index bytes).

  Fixpoint ordered (results : list (option (option (nat * encoded)))) :
      option (list (nat * encoded)) :=
    match results with
    | [] => Some []
    | None :: _ => None
    | Some None :: rest => ordered rest
    | Some (Some value) :: rest => option_map (cons value) (ordered rest)
    end.

  Definition join (a b : option (list (nat * encoded))) :=
    match a, b with
    | Some x, Some y => Some (x ++ y)
    | _, _ => None
    end.

  Lemma ordered_app left right :
    ordered (left ++ right) = join (ordered left) (ordered right).
  Proof.
    induction left as [|[[value|]|] tail IH]; simpl.
    - now destruct (ordered right).
    - rewrite IH; now destruct (ordered tail), (ordered right).
    - exact IH.
    - reflexivity.
  Qed.

  (* Each worker can finish out of order; the indexed join puts its result
     back in the input slot. Bounds on simultaneous jobs affect neither the
     leaf identity/order nor whether a failed batch can be offered. *)
  Theorem bounded_groups_preserve_leaves_and_refusal (groups : list (list job)) :
    ordered (map prepare (concat groups)) =
    fold_right (fun group rest => join (ordered (map prepare group)) rest)
      (Some []) groups.
  Proof.
    induction groups as [|group rest IH]; simpl; auto.
    now rewrite map_app, ordered_app, IH.
  Qed.

  Lemma failing_job_cannot_offer prefix j suffix :
    prepare j = None -> ordered (map prepare (prefix ++ j :: suffix)) = None.
  Proof.
    intros failed; rewrite map_app, ordered_app; simpl; rewrite failed; simpl.
    now destruct (ordered (map prepare prefix)).
  Qed.

  Lemma zero_chunk_omits_leaf index bytes :
    forallb (N.eqb 0) bytes = true -> prepare (index, bytes) = Some None.
  Proof. intros zeros; unfold prepare; now rewrite zeros. Qed.
End Preparation.
