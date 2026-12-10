From Stdlib Require Import List Bool.
Import ListNotations.

(* The application may replace a window only when the pinned singleton
   read verified every selected receipt and chunk. If selection, reading,
   or decoding fails it sends the entire window through the original
   strict path. The shared read plan owns receipt/record pin and recheck;
   actual storage, checksums and safe join are outside this model. *)
Section OrderedChecks.
Context {Ref Error : Type}.
Variable check : Ref -> option Error.
Variable exact_pinned_success : list Ref -> bool.
Hypothesis pinned_sound : forall window, exact_pinned_success window = true ->
  Forall (fun r => check r = None) window.

Fixpoint first_error (refs : list Ref) : option Error :=
  match refs with
  | [] => None
  | r :: rs => match check r with Some e => Some e | None => first_error rs end
  end.

Fixpoint join_in_order (results : list (option Error)) : option Error :=
  match results with
  | [] => None
  | Some e :: _ => Some e
  | None :: rs => join_in_order rs
  end.

Definition scan window :=
  if exact_pinned_success window then None else first_error window.

Lemma strict_success window : first_error window = None <->
  Forall (fun r => check r = None) window.
Proof.
  induction window as [|r rs IH]; simpl.
  - split; auto.
  - destruct (check r) eqn:E.
    + split; [discriminate|intro H; inversion H; congruence].
    + rewrite IH. split; intro H; [constructor; auto|now inversion H].
Qed.

Lemma scan_equivalent window : scan window = first_error window.
Proof.
  unfold scan. destruct (exact_pinned_success window) eqn:E; [|reflexivity].
  symmetry; apply strict_success, pinned_sound, E.
Qed.

Lemma first_error_append left right :
  first_error (left ++ right) =
  match first_error left with Some e => Some e | None => first_error right end.
Proof.
  induction left as [|r left IH]; simpl; [reflexivity|].
  destruct (check r); auto.
Qed.

Theorem ordered_windows_preserve_failure windows :
  join_in_order (map scan windows) = first_error (concat windows).
Proof.
  induction windows as [|w ws IH]; simpl; [reflexivity|].
  rewrite scan_equivalent, first_error_append, IH. now destruct (first_error w).
Qed.

Theorem successful_windows_check_every_reference windows :
  join_in_order (map scan windows) = None ->
  Forall (fun r => check r = None) (concat windows).
Proof. rewrite ordered_windows_preserve_failure. apply strict_success. Qed.
End OrderedChecks.

Print Assumptions ordered_windows_preserve_failure.
Print Assumptions successful_windows_check_every_reference.
