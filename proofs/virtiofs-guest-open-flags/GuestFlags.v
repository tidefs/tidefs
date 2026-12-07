(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Strings.String Numbers.DecimalString.
Local Open Scope N_scope.
Inductive abi := Strict | LinuxArm64.
Definition arm a := match a with Strict=>false|LinuxArm64=>true end.
Definition large:N := 131072.
Definition nonblock:N := 2048.
Definition nofollow:N := 32768.
(* Only after the guest resolves a regular node. NOFOLLOW does not grant
   permission to follow a link, or make this namespace support symlinks. *)
Definition mask := N.lor large (N.lor nonblock nofollow).
Definition known f := N.land f mask = f.
Definition normalized a f := if arm a && (N.land f mask =? f) then 0 else f.
Theorem strict_exact f : normalized Strict f=f. Proof. reflexivity. Qed.
Theorem zero_exact a f : normalized a f=0 <-> f=0 \/ (a=LinuxArm64 /\ known f).
Proof. unfold normalized,known;destruct a;cbn [arm andb];[intuition discriminate|destruct(N.land f mask =? f) eqn:E;[apply N.eqb_eq in E|apply N.eqb_neq in E];intuition congruence]. Qed.
Theorem other_bits_preserved a f : ~known f -> normalized a f=f.
Proof. unfold normalized,known;intro H;apply N.eqb_neq in H;rewrite H,andb_false_r;reflexivity. Qed.
Lemma known_excludes f bits : known f -> N.land mask bits=0 -> N.land f bits=0.
Proof. unfold known;intros H B;rewrite <-H at 1;rewrite <-N.land_assoc,B,N.land_0_r;reflexivity. Qed.
Theorem disjoint_preserved a f bits : N.land mask bits=0 -> N.land (normalized a f) bits=N.land f bits.
Proof. intros B;unfold normalized;destruct (arm a && _) eqn:E;[apply andb_true_iff in E as [_ E];apply N.eqb_eq in E;rewrite (known_excludes f bits E B),N.land_0_l|];reflexivity. Qed.
Theorem access_preserved a f : N.land (normalized a f) 3=N.land f 3 /\ N.land (normalized a f) 512=N.land f 512.
Proof. split;apply disjoint_preserved;reflexivity. Qed.
Theorem directory_bit_preserved a f : N.land (normalized a f) 16384=N.land f 16384.
Proof. apply disjoint_preserved;reflexivity. Qed.
Open Scope string_scope.
Definition number (n:N) := NilZero.string_of_uint (N.to_uint n).
Redirect "guest-open-flags" Eval vm_compute in ("if matches!(abi, GuestOpenAbi::LinuxArm64) && (flags & "++number mask++") == flags { 0 } else { flags }").
