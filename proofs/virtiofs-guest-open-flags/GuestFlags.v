(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Strings.String Numbers.DecimalString.
Local Open Scope N_scope.
Inductive abi := Strict | LinuxArm64 | LinuxX86_64.
Definition arm a := match a with LinuxArm64=>true | _=>false end.
Definition large:N := 131072.
Definition nonblock:N := 2048.
Definition nofollow:N := 32768.
Definition x86_large:N := 32768.
(* Only after the guest resolves a regular node. NOFOLLOW does not grant
   permission to follow a link, or make this namespace support symlinks. *)
Definition mask a := match a with
 | Strict => 0 | LinuxArm64 => N.lor large (N.lor nonblock nofollow)
 | LinuxX86_64 => x86_large end.
Definition known a f := N.land f (mask a) = f.
Definition normalized a f := if N.land f (mask a) =? f then 0 else f.
Theorem strict_exact f : normalized Strict f=f.
Proof. unfold normalized,mask. rewrite N.land_0_r. destruct (N.eqb_spec 0 f); congruence. Qed.
Theorem zero_exact a f : normalized a f=0 <-> known a f.
Proof. unfold normalized,known. destruct (N.eqb_spec (N.land f (mask a)) f) as [E|E].
  - intuition.
  - split; [intros ->; reflexivity | contradiction]. Qed.
Theorem other_bits_preserved a f : ~known a f -> normalized a f=f.
Proof. unfold normalized,known;intro H;apply N.eqb_neq in H;rewrite H;reflexivity. Qed.
Lemma known_excludes a f bits : known a f -> N.land (mask a) bits=0 -> N.land f bits=0.
Proof. unfold known;intros H B;rewrite <-H at 1;rewrite <-N.land_assoc,B,N.land_0_r;reflexivity. Qed.
Theorem disjoint_preserved a f bits : N.land (mask a) bits=0 -> N.land (normalized a f) bits=N.land f bits.
Proof. intros B;unfold normalized;destruct (N.eqb_spec (N.land f (mask a)) f) as [E|E];
  [rewrite (known_excludes a f bits E B),N.land_0_l|];reflexivity. Qed.
Theorem access_preserved a f : N.land (normalized a f) 3=N.land f 3 /\ N.land (normalized a f) 512=N.land f 512.
Proof. split;apply disjoint_preserved;destruct a;reflexivity. Qed.
Theorem directory_bit_preserved a f :
  let bit := match a with LinuxX86_64 => 65536 | _ => 16384 end in
  N.land (normalized a f) bit=N.land f bit.
Proof. apply disjoint_preserved;destruct a;reflexivity. Qed.
(* Accept the ABI's complete sync encodings only. The high bit alone
   is not O_SYNC. The writer already publishes and confirms each write
   before a success reply, so both accepted encodings use that floor. *)
Definition dsync : N := 4096.
Definition osync : N := 1052672.
Definition sync_bits f := N.land f osync.
Definition can_strip a (write:bool) f :=
  arm a && write && ((sync_bits f =? dsync) || (sync_bits f =? osync)).
Definition strip a write f := if can_strip a write f then N.ldiff f osync else f.
Definition open_flags a write f := normalized a (strip a write f).

Theorem no_write_flags_unchanged a f : open_flags a false f = normalized a f.
Proof. unfold open_flags,strip,can_strip. now destruct a. Qed.
Theorem strict_write_flags_unchanged f : open_flags Strict true f = f.
Proof. apply strict_exact. Qed.
Theorem exact_sync_modes :
  open_flags LinuxArm64 true (N.lor (mask LinuxArm64) dsync) = 0 /\
  open_flags LinuxArm64 true (N.lor (mask LinuxArm64) osync) = 0 /\
  open_flags LinuxArm64 true (N.ldiff osync dsync) <> 0.
Proof. vm_compute; intuition discriminate. Qed.
Theorem other_open_bits_preserved a write f bits :
  N.land (mask a) bits = 0 -> N.land osync bits = 0 ->
  N.land (open_flags a write f) bits = N.land f bits.
Proof.
  intros M S. unfold open_flags. rewrite disjoint_preserved by assumption.
  unfold strip. destruct (can_strip a write f); [|reflexivity].
  apply N.bits_inj; intro n.
  rewrite !N.land_spec, N.ldiff_spec.
  pose proof (f_equal (fun v => N.testbit v n) S) as D.
  change (N.testbit (N.land osync bits) n = false) in D. rewrite N.land_spec in D.
  destruct (N.testbit f n), (N.testbit osync n), (N.testbit bits n); discriminate || reflexivity.
Qed.
Theorem mutation_flags_preserved a w f :
  N.land (open_flags a w f) 1539 = N.land f 1539.
Proof. apply other_open_bits_preserved; destruct a; reflexivity. Qed. (* access, append, truncate *)

Open Scope string_scope.
Definition number (n:N) := NilZero.string_of_uint (N.to_uint n).
Set Printing Width 1000.
Redirect "guest-open-flags" Eval vm_compute in
  ("{ let sync = flags & "++number osync++"; let flags = if arm && write && matches!(sync, "++number dsync++" | "++number osync++") { flags & !"++number osync++" } else { flags }; let mask = match self { Self::Strict => 0, Self::LinuxArm64 => "++number(mask LinuxArm64)++", Self::LinuxX86_64 => "++number(mask LinuxX86_64)++" }; if (flags & mask) == flags { 0 } else { flags } }").
