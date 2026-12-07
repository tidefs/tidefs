if stop { Next::Stop } else if again || high || normal { Next::Serve } else { Next::Wait }
