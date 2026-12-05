(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require VolumeAppend.
Local Open Scope string_scope.
Definition pred (s:string) := s ++ ".saturating_sub(1)".
Definition stage := "{
    let mut staged = Vec::with_capacity(updates.len());
    let mut image = [0; tidefs_canonical_frame::FRAME_BYTES];
    for (ord, bytes) in &updates {
        let expected = self.member.prepare_image(key(id, Kind::Data, *ord, g), bytes, &mut image)?;
        let p = self.member.write_prepared(expected, &image, &mut sync_data)?;
        staged.push((*ord, bytes.as_slice(), p));
    }
    let earlier = " ++ VolumeAppend.older_count pred "staged.len()" ++ ";
    for (_, bytes, p) in staged.iter().take(earlier) {
        let observed = self.member.member.read_frame(p).inspect_err(|_| self.member.fenced = true)?;
        if observed != *bytes { self.member.fenced = true; return Err(Error::ReadbackMismatch); }
    }
    for (ord, _, p) in staged { v.chunks.insert(ord, p); }
}".
Set Printing Width 2000.
Redirect "volume-append-batch" Eval vm_compute in stage.
