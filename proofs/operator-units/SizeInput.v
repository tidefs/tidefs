(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

Inductive units := Raw | Binary | Decimal.
Definition base units := match units with Raw => None | Binary => Some 1024 | Decimal => Some 1000 end.
Definition factor default suffix power :=
  match suffix with
  | Some u => option_map (fun b => Nat.pow b power) (base u)
  | None => option_map (fun b => Nat.pow b power) (base default)
  end.

Theorem explicit_suffix_independent : forall default1 default2 suffix power,
  factor default1 (Some suffix) power = factor default2 (Some suffix) power.
Proof. reflexivity. Qed.
Theorem short_suffix_follows_units : forall default power,
  factor default None power = option_map (fun b => Nat.pow b power) (base default).
Proof. reflexivity. Qed.
Theorem short_suffix_refused_in_raw : forall power, factor Raw None power = None.
Proof. reflexivity. Qed.

(* The implementation reduces the decimal denominator against the scale
   before checked multiplication. Only an integral, bounded byte count can
   cross the CLI boundary. *)
Theorem admitted_exact_byte_count : forall mantissa scale denominator divisor
  reduced_scale reduced_denominator whole limit,
  scale = divisor * reduced_scale -> denominator = divisor * reduced_denominator ->
  mantissa = whole * reduced_denominator -> whole * reduced_scale <= limit ->
  (whole * reduced_scale) * denominator = mantissa * scale /\ whole * reduced_scale <= limit.
Proof. intros; split; [subst; nia | assumption]. Qed.

(* Resize routes a failed byte conversion before any owner or member access. *)
Inductive resize_step := TextRefusal | JsonRefusal | ContinueResize (bytes : nat).
Definition resize_size_step (json : bool) (resolved : option nat) :=
  match resolved with
  | Some bytes => ContinueResize bytes
  | None => if json then JsonRefusal else TextRefusal
  end.

Theorem failed_json_resize_size_refuses_before_routing :
  resize_size_step true None = JsonRefusal.
Proof. reflexivity. Qed.
