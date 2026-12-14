(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List Arith.
Import ListNotations.

(* The adapter holds one immutable path-cache view during a synchronous
   lookup. Eager path construction has no observable effect on error.
   Path equality is byte equality, not just inode identity: hard-link
   aliases use the last successfully looked-up path. *)
Definition byte := nat.
Definition path := list byte.
Definition separator : byte := 47.
Definition is_root (parent : path) :=
  match parent with [b] => Nat.eqb b separator | _ => false end.
Definition prefix (parent : path) :=
  if is_root parent then [] else parent.
Definition child (parent name : path) : path := prefix parent ++ separator :: name.

(* Compare against the borrowed parent bytes and name without materializing
   the candidate. A short cached path, excess bytes or a wrong separator
   cannot match. A non-root parent is not shortened or normalized. *)
Fixpoint consume (wanted cached : path) : option path :=
  match wanted, cached with
  | [], _ => Some cached
  | x :: xs, y :: ys => if Nat.eqb x y then consume xs ys else None
  | _ , _ => None
  end.
Definition matches (parent name cached : path) : bool :=
  match consume (prefix parent) cached with
  | Some (b :: tail) => Nat.eqb b separator && (if list_eq_dec Nat.eq_dec tail name then true else false)
  | _ => false
  end.

Lemma consume_exact wanted cached rest :
  consume wanted cached = Some rest <-> cached = wanted ++ rest.
Proof.
  revert cached. induction wanted as [|x xs IH]; intros [|y ys]; simpl.
  - split; congruence.
  - split; congruence.
  - split; discriminate.
  - destruct (Nat.eqb x y) eqn:E.
    + apply Nat.eqb_eq in E. subst y. rewrite IH. split; congruence.
    + apply Nat.eqb_neq in E. split; congruence.
Qed.

Theorem matches_exact parent name cached :
  matches parent name cached = true <-> cached = child parent name.
Proof.
  unfold matches, child.
  destruct (consume (prefix parent) cached) as [[|b tail]|] eqn:C.
  - split; [discriminate|]. intro H.
    assert (consume (prefix parent) cached = Some (separator :: name))
      by (apply consume_exact; exact H). congruence.
  - assert (H : cached = prefix parent ++ b :: tail) by (apply consume_exact; exact C).
    rewrite H. destruct (Nat.eqb b separator) eqn:E; simpl.
    + apply Nat.eqb_eq in E. subst b.
      destruct (list_eq_dec Nat.eq_dec tail name) as [same | different].
      * subst tail. split; reflexivity.
      * split; [discriminate |]. intro Heq.
        apply app_inv_head in Heq. congruence.
    + apply Nat.eqb_neq in E. split; [discriminate|]. intro Heq.
      apply app_inv_head in Heq. congruence.
  - split; [discriminate|]. intro H.
    assert (consume (prefix parent) cached = Some (separator :: name))
      by (apply consume_exact; exact H). congruence.
Qed.

Section Lookup.
  Context {Attr Err : Type}.
  Inductive reply := Accepted (attr : Attr) | Refused (err : Err).
  (* Establish the parent before validating the component. Neither path-cache
     choice substitutes for authorization, namespace or inode resolution. *)
  Variable resolve : path -> path -> reply.
  Definition update (current change : option path) : option path :=
    match change with Some p => Some p | None => current end.
  Definition eager parent name previous : reply * option path :=
    match resolve parent name with
    | Accepted attr => (Accepted attr, Some (child parent name))
    | Refused err => (Refused err, previous)
    end.
  Definition retained parent name previous : reply * option path :=
    match resolve parent name with
    | Refused err => (Refused err, None)
    | Accepted attr =>
        (Accepted attr,
         match previous with
         | Some p => if matches parent name p then None else Some (child parent name)
         | None => Some (child parent name)
         end)
    end.

  Theorem retained_same_reply_and_selected_path parent name previous :
    let '(reply, change) := retained parent name previous in
    (reply, update previous change) = eager parent name previous.
  Proof.
    unfold retained, eager; destruct (resolve parent name); simpl; try reflexivity.
    destruct previous as [p|]; simpl; try reflexivity.
    destruct (matches parent name p) eqn:E; simpl; try reflexivity.
    apply matches_exact in E. now rewrite E.
  Qed.

  Theorem exact_path_requires_no_replacement parent name attr :
    resolve parent name = Accepted attr ->
    retained parent name (Some (child parent name)) = (Accepted attr, None).
  Proof.
    intro H. unfold retained. rewrite H. simpl.
    replace (matches parent name (child parent name)) with true; [reflexivity|].
    symmetry. now apply matches_exact.
  Qed.

  Theorem refused_lookup_never_changes_path parent name previous err :
    resolve parent name = Refused err ->
    retained parent name previous = (Refused err, None).
  Proof. intro H. unfold retained. now rewrite H. Qed.
End Lookup.

Print Assumptions matches_exact.
Print Assumptions retained_same_reply_and_selected_path.
Print Assumptions exact_path_requires_no_replacement.
Print Assumptions refused_lookup_never_changes_path.

(* A walk proposes one binding; its unrelated observations are not cache
   entries. A successful child lookup may also keep the recovered parent. *)
Definition cold_fill (parent child : nat) (accepted : bool) : list nat :=
  if accepted then [parent; child] else [].

Theorem cold_fill_only_requested parent child accepted inode :
  In inode (cold_fill parent child accepted) -> inode = parent \/ inode = child.
Proof. destruct accepted; simpl; intuition congruence. Qed.

Theorem cold_fill_refusal_keeps_no_binding parent child :
  cold_fill parent child false = [].
Proof. reflexivity. Qed.

Print Assumptions cold_fill_only_requested.
Print Assumptions cold_fill_refusal_keeps_no_binding.
