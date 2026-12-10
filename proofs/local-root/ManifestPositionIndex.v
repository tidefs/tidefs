From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* The duplicate gate compares exact keys. Locations in the map are logical
   row ordinals; the map's internal order is never used to emit rows. *)
Section Manifest.
Context {Key Row : Type}.
Variable key : Row -> Key.
Variable eqb : Key -> Key -> bool.
Hypothesis key_eq : forall k other, eqb k other = true <-> k = other.

Fixpoint lookup (k : Key) (index : list (Key * nat)) : option nat :=
  match index with
  | [] => None
  | (other, pos) :: more => if eqb k other then Some pos else lookup k more
  end.

Lemma lookup_is_membership k index :
  option_map (fun _ => tt) (lookup k index) =
  if existsb (eqb k) (map fst index) then Some tt else None.
Proof.
  induction index as [|[other pos] more IH]; simpl; auto.
  destruct (eqb k other); simpl; auto.
Qed.

Fixpoint legacy_accepts (seen : list Key) (rows : list Row) : bool :=
  match rows with
  | [] => true
  | row :: more =>
    if existsb (eqb (key row)) seen then false
    else legacy_accepts (key row :: seen) more
  end.

Fixpoint index_as_decoded (pos : nat) (index : list (Key * nat)) (rows : list Row)
  : option (list (Key * nat)) :=
  match rows with
  | [] => Some index
  | row :: more =>
    match lookup (key row) index with
    | Some _ => None
    | None => index_as_decoded (S pos) ((key row, pos) :: index) more
    end
  end.

Theorem same_duplicate_gate rows pos index :
  (match index_as_decoded pos index rows with Some _ => true | None => false end) =
  legacy_accepts (map fst index) rows.
Proof.
  revert pos index. induction rows as [|row more IH]; intros pos index; simpl; auto.
  pose proof (lookup_is_membership (key row) index) as Same.
  destruct (lookup (key row) index), (existsb (eqb (key row)) (map fst index));
    simpl in Same; try discriminate; auto.
Qed.

Lemma lookup_contains_exact_pair k pos index :
  lookup k index = Some pos -> In (k, pos) index.
Proof.
  induction index as [|[other at_pos] more IH]; simpl; [discriminate |].
  destruct (eqb k other) eqn:Same; intro H.
  - apply key_eq in Same. injection H as E. subst. now left.
  - right. now apply IH.
Qed.

Definition valid_positions (prefix : list Row) (index : list (Key * nat)) :=
  forall k pos, In (k, pos) index -> exists row, nth_error prefix pos = Some row /\ key row = k.

Theorem positions_name_exact_rows prefix rows index final :
  valid_positions prefix index ->
  index_as_decoded (length prefix) index rows = Some final ->
  valid_positions (prefix ++ rows) final.
Proof.
  revert prefix index. induction rows as [|row more IH]; intros prefix index Valid Indexed.
  - simpl in Indexed. injection Indexed as E. subst. now rewrite app_nil_r.
  - simpl in Indexed. destruct (lookup (key row) index); try discriminate.
    replace (prefix ++ row :: more) with ((prefix ++ [row]) ++ more) by
      (rewrite <- app_assoc; reflexivity).
    apply IH with (index := (key row, length prefix) :: index).
    + intros k pos [Head|Old].
      * injection Head as E P. subst. exists row. split; auto.
        rewrite nth_error_app2 by lia. now rewrite Nat.sub_diag.
      * destruct (Valid k pos Old) as [old [At BoundKey]]. exists old. split; auto.
        rewrite nth_error_app1; auto. apply nth_error_Some. now rewrite At.
    + rewrite length_app. simpl. now rewrite Nat.add_1_r.
Qed.
End Manifest.

Print Assumptions same_duplicate_gate.
Print Assumptions positions_name_exact_rows.
