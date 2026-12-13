(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import String.
Open Scope string_scope.

(* CLI admission selects a wire format before choosing an export source. *)
Inductive wire_format := Vfssend1 | Vfssend2.

Definition admit (requested : option string) : option wire_format :=
  match requested with
  | None => Some Vfssend1
  | Some name =>
      if String.eqb name "vfssend1" then Some Vfssend1
      else if String.eqb name "vfssend2" then Some Vfssend2
      else None
  end.

Theorem unknown_format_is_not_admitted name :
  name <> "vfssend1" -> name <> "vfssend2" -> admit (Some name) = None.
Proof.
  intros not_v1 not_v2. simpl.
  apply String.eqb_neq in not_v1. apply String.eqb_neq in not_v2.
  now rewrite not_v1, not_v2.
Qed.

Theorem supported_formats_select_the_matching_stream :
  admit (Some "vfssend1") = Some Vfssend1 /\
  admit (Some "vfssend2") = Some Vfssend2.
Proof. split; reflexivity. Qed.

Theorem omitted_format_selects_v1 : admit None = Some Vfssend1.
Proof. reflexivity. Qed.
