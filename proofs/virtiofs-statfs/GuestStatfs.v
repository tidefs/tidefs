(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Lia Bool Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
(* Header-only input, contiguous reply header and one 80-byte kstatfs body.
   This is not DESTROY: its reply-header descriptor has NEXT set. *)
Definition at_part := 1. Definition header_len := 16. Definition write_next := 3.
Definition skip_arg part len flags := (part=?at_part) && (len=?header_len) && (flags=?write_next).
Theorem skip_exact p n f : skip_arg p n f=true <-> p=1 /\ n=16 /\ f=3.
Proof. unfold skip_arg;rewrite !Bool.andb_true_iff,!N.eqb_eq;tauto. Qed.
Definition gate (owner root live:bool) := if owner then if root || live then None else Some 116 else Some 13.
Theorem admitted o r l : gate o r l=None <-> o=true /\ (r=true \/ l=true).
Proof. destruct o,r,l;cbn;intuition congruence. Qed.
Inductive field := Blocks | Free | Avail | Inodes | Unused | Bsize | NameMax | Frsize.
Definition fields := [Blocks; Free; Avail; Inodes; Unused; Bsize; NameMax; Frsize].
Definition offset f := match f with Blocks=>0|Free=>8|Avail=>16|Inodes=>24|Unused=>32|Bsize=>40|NameMax=>44|Frsize=>48 end.
Definition width f := match f with Bsize|NameMax|Frsize=>4|_=>8 end.
Theorem disjoint a b : a<>b -> offset a+width a<=offset b \/ offset b+width b<=offset a.
Proof. destruct a,b;cbn;intuition lia. Qed.
Theorem before_padding f : offset f+width f<=52. Proof. destruct f;cbn;lia. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition scalar f := match f with Blocks=>"space.blocks"|Free=>"space.free"|Avail=>"space.available"|Inodes=>"space.files"|Unused=>"space.files_free"|Bsize|Frsize=>"4096u32"|NameMax=>"255u32" end.
Definition put f := "bytes["++digits(offset f)++".."++digits(offset f + width f)++"].copy_from_slice(&"++scalar f++".to_le_bytes());".
Definition err opt := match opt with None=>"None"|Some n=>"Some("++digits n++")" end.
Set Printing Width 2000.
Redirect "statfs-tail" Eval vm_compute in ("part == "++digits at_part++" && len == "++digits header_len++" && flags == "++digits write_next).
Redirect "statfs-gate" Eval vm_compute in ("if request_owner != owner { "++err(gate false false false)++" } else if node != 1 && (node == 0 || credits.count(node) == 0) { "++err(gate true false false)++" } else { "++err(gate true true false)++" }").
Redirect "statfs-body" Eval vm_compute in ("{ let mut bytes = [0u8; 80]; "++String.concat " " (List.map put fields)++" bytes }").
